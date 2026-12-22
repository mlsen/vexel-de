//! Pairing through BlueZ's D-Bus API, with an `org.bluez.Agent1` that puts BlueZ's questions
//! (compare this passkey, enter the PIN, …) to the Bluetooth page.
//!
//! `bluetoothctl pair` run as a one-shot command has no agent: only devices that need no
//! confirmation at all could be paired that way. The agent here is registered on the same
//! connection that calls `Device1.Pair()`, which is the agent BlueZ asks for that pairing;
//! it is not made the default agent, so pairings started elsewhere do not land here.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use zbus::blocking::{Connection, Proxy};
use zbus::interface;
use zbus::proxy::CacheProperties;
use zbus::zvariant::ObjectPath;

use crate::bt_pair::{PairAnswer, PairPrompt};

const BLUEZ: &str = "org.bluez";
const AGENT_PATH: &str = "/org/vexel/settings/BluetoothAgent";
/// The agent can show a code and take one: BlueZ then picks whatever the device supports.
const AGENT_CAPABILITY: &str = "KeyboardDisplay";
/// Upper bound for one D-Bus call. BlueZ gives up on a pairing by itself well before.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);

/// What the agent tells the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEvent {
    Prompt(PairPrompt),
    /// BlueZ took its last question back.
    Withdrawn,
}

pub type Notify = Arc<dyn Fn(AgentEvent) + Send + Sync>;

#[derive(Default)]
struct ControlState {
    /// An agent method waits for [`PairControl::answer`].
    waiting: bool,
    answer: Option<PairAnswer>,
    waker: Option<Waker>,
    /// The user called the pairing off.
    cancelled: bool,
    /// The pairing in progress: connection and device path, for `CancelPairing`.
    target: Option<(Connection, String)>,
}

/// The UI's hand on a pairing that runs on the Bluetooth worker thread, which sits in
/// `Device1.Pair()` until BlueZ is done and cannot take commands meanwhile.
#[derive(Clone, Default)]
pub struct PairControl(Arc<Mutex<ControlState>>);

impl PairControl {
    fn lock(&self) -> MutexGuard<'_, ControlState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A new pairing is about to be requested: forget the last one. Called where the
    /// request is made, so a cancel that follows it is never lost.
    pub fn reset(&self) {
        *self.lock() = ControlState::default();
    }

    /// The reply to the prompt the agent is waiting on. Ignored when nothing waits.
    pub fn answer(&self, answer: PairAnswer) {
        let waker = {
            let mut st = self.lock();
            if !st.waiting {
                return;
            }
            st.waiting = false;
            st.answer = Some(answer);
            st.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Calls the pairing off: a waiting prompt is refused and BlueZ is told to stop.
    pub fn cancel(&self) {
        let target = {
            let mut st = self.lock();
            st.cancelled = true;
            st.target.clone()
        };
        self.answer(PairAnswer::Reject);
        if let Some((conn, device)) = target {
            // Not on the caller's thread: that is the UI.
            let _ = std::thread::Builder::new()
                .name("vexel-bt-cancel".into())
                .spawn(move || {
                    if let Ok(dev) = proxy(&conn, &device, "org.bluez.Device1") {
                        let _ = dev.call::<_, _, ()>("CancelPairing", &());
                    }
                });
        }
    }

    fn was_cancelled(&self) -> bool {
        self.lock().cancelled
    }

    fn set_target(&self, target: Option<(Connection, String)>) {
        self.lock().target = target;
    }

    /// An agent method starts waiting. `false` when the user already cancelled.
    fn expect_answer(&self) -> bool {
        let mut st = self.lock();
        st.answer = None;
        st.waiting = !st.cancelled;
        st.waiting
    }
}

struct AnswerFuture(PairControl);

impl Future for AnswerFuture {
    type Output = PairAnswer;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut st = self.0.lock();
        match st.answer.take() {
            Some(answer) => Poll::Ready(answer),
            None => {
                st.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum AgentError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
}

fn rejected() -> AgentError {
    AgentError::Rejected("rejected".into())
}

struct PairAgent {
    /// Object path of the device being paired; nothing else is answered.
    device: String,
    notify: Notify,
    ctl: PairControl,
}

impl PairAgent {
    fn check(&self, device: &ObjectPath<'_>) -> Result<(), AgentError> {
        if device.as_str() == self.device {
            Ok(())
        } else {
            Err(rejected())
        }
    }

    async fn ask(
        &self,
        device: &ObjectPath<'_>,
        prompt: PairPrompt,
    ) -> Result<PairAnswer, AgentError> {
        self.check(device)?;
        if !self.ctl.expect_answer() {
            return Err(rejected());
        }
        (self.notify)(AgentEvent::Prompt(prompt));
        match AnswerFuture(self.ctl.clone()).await {
            PairAnswer::Reject => Err(rejected()),
            answer => Ok(answer),
        }
    }
}

#[interface(name = "org.bluez.Agent1")]
impl PairAgent {
    fn release(&self) {}

    async fn request_pin_code(&self, device: ObjectPath<'_>) -> Result<String, AgentError> {
        match self.ask(&device, PairPrompt::EnterPin).await? {
            PairAnswer::Pin(pin) => Ok(pin),
            _ => Err(rejected()),
        }
    }

    fn display_pin_code(&self, device: ObjectPath<'_>, pincode: String) -> Result<(), AgentError> {
        self.check(&device)?;
        (self.notify)(AgentEvent::Prompt(PairPrompt::TypePin(pincode)));
        Ok(())
    }

    async fn request_passkey(&self, device: ObjectPath<'_>) -> Result<u32, AgentError> {
        match self.ask(&device, PairPrompt::EnterPasskey).await? {
            PairAnswer::Passkey(passkey) => Ok(passkey),
            _ => Err(rejected()),
        }
    }

    fn display_passkey(&self, device: ObjectPath<'_>, passkey: u32, entered: u16) {
        if self.check(&device).is_ok() {
            (self.notify)(AgentEvent::Prompt(PairPrompt::TypePasskey {
                passkey,
                entered,
            }));
        }
    }

    async fn request_confirmation(
        &self,
        device: ObjectPath<'_>,
        passkey: u32,
    ) -> Result<(), AgentError> {
        self.ask(&device, PairPrompt::ConfirmPasskey(passkey))
            .await
            .map(|_| ())
    }

    async fn request_authorization(&self, device: ObjectPath<'_>) -> Result<(), AgentError> {
        self.ask(&device, PairPrompt::Authorize).await.map(|_| ())
    }

    /// A profile of the device connects before it is trusted: part of the pairing the user
    /// asked for.
    fn authorize_service(&self, device: ObjectPath<'_>, _uuid: String) -> Result<(), AgentError> {
        self.check(&device)
    }

    /// BlueZ no longer wants the answer it asked for.
    fn cancel(&self) {
        self.ctl.answer(PairAnswer::Reject);
        (self.notify)(AgentEvent::Withdrawn);
    }
}

fn proxy<'a>(conn: &'a Connection, path: &str, iface: &'static str) -> zbus::Result<Proxy<'a>> {
    zbus::blocking::proxy::Builder::<Proxy<'a>>::new(conn)
        .destination(BLUEZ)?
        .path(path.to_string())?
        .interface(iface)?
        .cache_properties(CacheProperties::No)
        .build()
}

fn error_name(e: &zbus::Error) -> Option<&str> {
    match e {
        zbus::Error::MethodError(name, _, _) => Some(name.as_str()),
        _ => None,
    }
}

/// Why a pairing failed, for the status line.
fn pair_error(e: &zbus::Error, cancelled: bool) -> String {
    if cancelled {
        return vexel_i18n::t("settings.bluetooth.pair_cancelled");
    }
    let key = match error_name(e) {
        Some("org.bluez.Error.AuthenticationCanceled") => "settings.bluetooth.pair_cancelled",
        Some("org.bluez.Error.AuthenticationRejected") => "settings.bluetooth.pair_rejected",
        Some("org.bluez.Error.AuthenticationFailed") => "settings.bluetooth.pair_failed_auth",
        Some("org.bluez.Error.AuthenticationTimeout") => "settings.bluetooth.pair_timeout",
        Some("org.bluez.Error.ConnectionAttemptFailed") => "settings.bluetooth.pair_unreachable",
        Some("org.bluez.Error.InProgress") => "settings.bluetooth.pair_in_progress",
        Some(
            "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner",
        ) => "settings.bluetooth.unavailable",
        _ => {
            let detail = match e {
                zbus::Error::MethodError(name, msg, _) => {
                    msg.clone().unwrap_or_else(|| name.to_string())
                }
                zbus::Error::InputOutput(io) if io.kind() == std::io::ErrorKind::TimedOut => {
                    return vexel_i18n::t("settings.bluetooth.pair_timeout");
                }
                other => other.to_string(),
            };
            return vexel_i18n::tf("settings.bluetooth.pair_failed", &[("error", &detail)]);
        }
    };
    vexel_i18n::t(key)
}

/// Object path and display name of the device with this address, as BlueZ knows it.
fn find_device(conn: &Connection, mac: &str) -> Result<(String, String), String> {
    let objects = zbus::blocking::fdo::ObjectManagerProxy::builder(conn)
        .destination(BLUEZ)
        .and_then(|b| b.path("/"))
        .and_then(|b| b.cache_properties(CacheProperties::No).build())
        .map_err(|e| pair_error(&e, false))?
        .get_managed_objects()
        .map_err(|e| pair_error(&e.into(), false))?;
    for (path, ifaces) in &objects {
        let Some(props) = ifaces
            .iter()
            .find(|(name, _)| name.as_str() == "org.bluez.Device1")
            .map(|(_, props)| props)
        else {
            continue;
        };
        let text = |key: &str| {
            props
                .get(key)
                .and_then(|v| v.downcast_ref::<&str>().ok())
                .map(str::to_string)
        };
        if text("Address").is_some_and(|a| a.eq_ignore_ascii_case(mac)) {
            let name = text("Alias")
                .or_else(|| text("Name"))
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| mac.to_string());
            return Ok((path.to_string(), name));
        }
    }
    Err(vexel_i18n::t("settings.bluetooth.pair_not_found"))
}

/// Pairs with the device at `mac`, trusts it and connects. BlueZ's questions on the way go
/// to `notify`; the answers come back through `ctl`. Blocks until the pairing is over.
pub fn pair_device(mac: &str, notify: Notify, ctl: &PairControl) -> Result<String, String> {
    let conn = zbus::blocking::connection::Builder::system()
        .and_then(|b| b.method_timeout(CALL_TIMEOUT).build())
        .map_err(|e| pair_error(&e, false))?;
    pair_device_on(&conn, mac, notify, ctl)
}

fn pair_device_on(
    conn: &Connection,
    mac: &str,
    notify: Notify,
    ctl: &PairControl,
) -> Result<String, String> {
    let (device, name) = find_device(conn, mac)?;
    let manager =
        proxy(conn, "/org/bluez", "org.bluez.AgentManager1").map_err(|e| pair_error(&e, false))?;
    let dev = proxy(conn, &device, "org.bluez.Device1").map_err(|e| pair_error(&e, false))?;
    let agent = PairAgent {
        device: device.clone(),
        notify,
        ctl: ctl.clone(),
    };
    conn.object_server()
        .at(AGENT_PATH, agent)
        .map_err(|e| pair_error(&e, false))?;
    let agent_path = ObjectPath::from_static_str_unchecked(AGENT_PATH);

    // `Ok(false)`: called off before BlueZ was asked to pair.
    let paired = (|| -> zbus::Result<bool> {
        manager.call::<_, _, ()>("RegisterAgent", &(&agent_path, AGENT_CAPABILITY))?;
        ctl.set_target(Some((conn.clone(), device.clone())));
        if ctl.was_cancelled() {
            return Ok(false);
        }
        match dev.call::<_, _, ()>("Pair", &()) {
            // Paired already (by another program, or a moment ago): go on to connect.
            Err(e) if error_name(&e) == Some("org.bluez.Error.AlreadyExists") => Ok(true),
            other => other.map(|()| true),
        }
    })();

    ctl.set_target(None);
    let _ = manager.call::<_, _, ()>("UnregisterAgent", &(&agent_path,));
    let _ = conn.object_server().remove::<PairAgent, _>(AGENT_PATH);

    if !paired.map_err(|e| pair_error(&e, ctl.was_cancelled()))? {
        return Err(vexel_i18n::t("settings.bluetooth.pair_cancelled"));
    }
    let _ = dev.set_property("Trusted", true);
    Ok(match dev.call::<_, _, ()>("Connect", &()) {
        Ok(()) => vexel_i18n::tf("sys.bluetooth.paired", &[("name", &name)]),
        // Paired, but nothing to connect to right now (a phone without an audio profile,
        // a device that went back to sleep): the pairing itself stands.
        Err(_) => vexel_i18n::tf("settings.bluetooth.paired_only", &[("name", &name)]),
    })
}

#[cfg(test)]
mod tests {
    //! No Bluetooth hardware is involved here: a stand-in for bluetoothd answers on a
    //! private peer-to-peer D-Bus connection and plays the device's side of each pairing
    //! method by calling the agent back, the way BlueZ does.

    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;

    use zbus::blocking::connection::Builder;

    use super::*;

    const MAC: &str = "AA:BB:CC:DD:EE:FF";
    const DEVICE_PATH: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF";

    /// What the stand-in device wants during `Pair()`.
    #[derive(Clone, Debug)]
    enum Script {
        JustWorks,
        /// Both sides show this passkey.
        Confirm(u32),
        /// Legacy device with a fixed PIN.
        Pin(&'static str),
        /// The device shows this passkey, to be typed on the computer.
        Passkey(u32),
        /// A keyboard: the computer shows the passkey, the digits arrive one by one.
        Keyboard(u32),
        /// Asks for authorization only.
        Authorize,
        /// Asks for confirmation, then gives up by itself.
        GivesUp(u32),
        AlreadyPaired,
        /// Pairs, but has nothing to connect to.
        NoProfiles,
    }

    #[derive(Debug, zbus::DBusError)]
    #[zbus(prefix = "org.bluez.Error")]
    enum BluezError {
        #[zbus(error)]
        ZBus(zbus::Error),
        AuthenticationFailed(String),
        AuthenticationRejected(String),
        AuthenticationCanceled(String),
        AlreadyExists(String),
        Failed(String),
    }

    type Log = Arc<Mutex<Vec<String>>>;

    struct FakeManager(Log);

    #[interface(name = "org.bluez.AgentManager1")]
    impl FakeManager {
        fn register_agent(&self, agent: ObjectPath<'_>, capability: String) {
            self.0
                .lock()
                .unwrap()
                .push(format!("register {agent} {capability}"));
        }
        fn unregister_agent(&self, agent: ObjectPath<'_>) {
            self.0.lock().unwrap().push(format!("unregister {agent}"));
        }
    }

    struct FakeDevice {
        script: Script,
        log: Log,
        trusted: bool,
        /// Wakes a `Pair()` that waits for `CancelPairing()`.
        cancel: PairControl,
    }

    impl FakeDevice {
        async fn agent_call<B>(
            conn: &zbus::Connection,
            method: &str,
            body: &B,
        ) -> zbus::Result<zbus::Message>
        where
            B: serde::Serialize + zbus::zvariant::DynamicType,
        {
            conn.call_method(
                None::<&str>,
                AGENT_PATH,
                Some("org.bluez.Agent1"),
                method,
                body,
            )
            .await
        }
    }

    #[interface(name = "org.bluez.Device1")]
    impl FakeDevice {
        #[zbus(property)]
        fn address(&self) -> String {
            MAC.to_ascii_lowercase()
        }
        #[zbus(property)]
        fn alias(&self) -> String {
            "Test Device".into()
        }
        #[zbus(property)]
        fn trusted(&self) -> bool {
            self.trusted
        }
        #[zbus(property)]
        fn set_trusted(&mut self, trusted: bool) {
            self.trusted = trusted;
            self.log.lock().unwrap().push(format!("trusted {trusted}"));
        }

        async fn pair(
            &self,
            #[zbus(connection)] conn: &zbus::Connection,
        ) -> Result<(), BluezError> {
            let dev = ObjectPath::from_static_str_unchecked(DEVICE_PATH);
            let rejected = |e: zbus::Error| match &e {
                zbus::Error::MethodError(name, _, _)
                    if name.as_str() == "org.bluez.Error.Rejected" =>
                {
                    if self.cancel.was_cancelled() {
                        BluezError::AuthenticationCanceled("cancelled".into())
                    } else {
                        BluezError::AuthenticationRejected("agent said no".into())
                    }
                }
                other => BluezError::Failed(other.to_string()),
            };
            match self.script.clone() {
                Script::JustWorks | Script::NoProfiles => Ok(()),
                Script::AlreadyPaired => Err(BluezError::AlreadyExists("Already Exists".into())),
                Script::Confirm(passkey) => {
                    Self::agent_call(conn, "RequestConfirmation", &(&dev, passkey))
                        .await
                        .map(|_| ())
                        .map_err(rejected)
                }
                Script::Authorize => Self::agent_call(conn, "RequestAuthorization", &(&dev,))
                    .await
                    .map(|_| ())
                    .map_err(rejected),
                Script::Pin(expected) => {
                    let reply = Self::agent_call(conn, "RequestPinCode", &(&dev,))
                        .await
                        .map_err(rejected)?;
                    let pin: String = reply.body().deserialize().map_err(BluezError::ZBus)?;
                    if pin == expected {
                        Ok(())
                    } else {
                        Err(BluezError::AuthenticationFailed("wrong PIN".into()))
                    }
                }
                Script::Passkey(expected) => {
                    let reply = Self::agent_call(conn, "RequestPasskey", &(&dev,))
                        .await
                        .map_err(rejected)?;
                    let passkey: u32 = reply.body().deserialize().map_err(BluezError::ZBus)?;
                    if passkey == expected {
                        Ok(())
                    } else {
                        Err(BluezError::AuthenticationFailed("wrong passkey".into()))
                    }
                }
                Script::Keyboard(passkey) => {
                    for entered in 0..=6u16 {
                        Self::agent_call(conn, "DisplayPasskey", &(&dev, passkey, entered))
                            .await
                            .map_err(rejected)?;
                    }
                    Ok(())
                }
                Script::GivesUp(passkey) => {
                    let conn2 = conn.clone();
                    let ask = conn.executor().spawn(
                        async move {
                            let dev = ObjectPath::from_static_str_unchecked(DEVICE_PATH);
                            Self::agent_call(&conn2, "RequestConfirmation", &(&dev, passkey)).await
                        },
                        "ask",
                    );
                    // The question is out; the device goes away before it is answered.
                    self.cancel.expect_answer();
                    AnswerFuture(self.cancel.clone()).await;
                    Self::agent_call(conn, "Cancel", &())
                        .await
                        .map_err(rejected)?;
                    assert!(
                        matches!(ask.await, Ok(Err(_))),
                        "the withdrawn question is refused"
                    );
                    Err(BluezError::AuthenticationCanceled("device gave up".into()))
                }
            }
        }

        fn cancel_pairing(&self) {
            self.log.lock().unwrap().push("cancel-pairing".into());
            self.cancel.lock().cancelled = true;
        }

        fn connect(&self) -> Result<(), BluezError> {
            self.log.lock().unwrap().push("connect".into());
            match self.script {
                Script::NoProfiles => Err(BluezError::Failed(
                    "br-connection-profile-unavailable".into(),
                )),
                _ => Ok(()),
            }
        }
    }

    /// What the stand-in for the UI does with the prompts it sees.
    type Ui = Box<dyn Fn(&PairPrompt, &PairControl) + Send>;

    struct Outcome {
        result: Result<String, String>,
        prompts: Vec<AgentEvent>,
        log: Log,
        /// The stand-in keeps answering until the outcome is dropped.
        _bluez: Connection,
    }

    impl Outcome {
        /// What the stand-in for bluetoothd was asked to do, in order.
        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }

        /// Waits for a call that is made from another thread.
        fn saw(&self, entry: &str) -> bool {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                if self.log().iter().any(|l| l == entry) {
                    return true;
                }
                if std::time::Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    fn run(script: Script, ui: Ui) -> Outcome {
        run_with(script, ui, |_| {})
    }

    fn run_with(script: Script, ui: Ui, before: impl FnOnce(&PairControl)) -> Outcome {
        let (bluez_end, our_end) = UnixStream::pair().unwrap();
        let log: Log = Arc::default();
        let device_cancel = PairControl::default();
        let guid = zbus::Guid::generate();

        let (server_log, server_script, server_cancel) =
            (log.clone(), script.clone(), device_cancel.clone());
        let server = std::thread::spawn(move || {
            Builder::async_io_unix_stream(bluez_end)
                .server(guid)
                .unwrap()
                .p2p()
                .serve_at("/", zbus::fdo::ObjectManager)
                .unwrap()
                .serve_at("/org/bluez", FakeManager(server_log.clone()))
                .unwrap()
                .serve_at(
                    DEVICE_PATH,
                    FakeDevice {
                        script: server_script,
                        log: server_log,
                        trusted: false,
                        cancel: server_cancel,
                    },
                )
                .unwrap()
                .build()
                .unwrap()
        });
        let conn = Builder::async_io_unix_stream(our_end)
            .p2p()
            .method_timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let bluez = server.join().unwrap();

        let ctl = PairControl::default();
        ctl.reset();
        before(&ctl);
        let (tx, rx) = mpsc::channel::<AgentEvent>();
        let tx = Mutex::new(tx);
        let (ui_ctl, ui_device_cancel) = (ctl.clone(), device_cancel.clone());
        let seen: Arc<Mutex<Vec<AgentEvent>>> = Arc::default();
        let seen_ui = seen.clone();
        let ui_thread = std::thread::spawn(move || {
            for event in rx {
                seen_ui.lock().unwrap().push(event.clone());
                if let AgentEvent::Prompt(prompt) = &event {
                    ui(prompt, &ui_ctl);
                    // A device that gives up does so once its question has been shown.
                    ui_device_cancel.answer(PairAnswer::Reject);
                }
            }
        });
        let notify: Notify = Arc::new(move |ev| {
            let _ = tx.lock().unwrap().send(ev);
        });
        let result = pair_device_on(&conn, MAC, notify, &ctl);
        // The agent is gone from the connection, and with it the last sender.
        drop(conn);
        ui_thread.join().unwrap();
        let prompts = seen.lock().unwrap().clone();
        Outcome {
            result,
            prompts,
            log,
            _bluez: bluez,
        }
    }

    fn msg(key: &str) -> String {
        vexel_i18n::t(key)
    }

    #[test]
    fn confirmed_passkey_pairs_trusts_and_connects() {
        let out = run(
            Script::Confirm(123456),
            Box::new(|prompt, ctl| {
                assert_eq!(*prompt, PairPrompt::ConfirmPasskey(123456));
                ctl.answer(PairAnswer::Accept);
            }),
        );
        assert_eq!(
            out.result,
            Ok(vexel_i18n::tf(
                "sys.bluetooth.paired",
                &[("name", "Test Device")]
            ))
        );
        assert_eq!(
            out.prompts,
            [AgentEvent::Prompt(PairPrompt::ConfirmPasskey(123456))]
        );
        assert_eq!(
            out.log(),
            [
                format!("register {AGENT_PATH} KeyboardDisplay"),
                format!("unregister {AGENT_PATH}"),
                "trusted true".to_string(),
                "connect".to_string(),
            ]
        );
    }

    #[test]
    fn refused_passkey_does_not_pair() {
        let out = run(
            Script::Confirm(1),
            Box::new(|_, ctl| ctl.answer(PairAnswer::Reject)),
        );
        assert_eq!(out.result, Err(msg("settings.bluetooth.pair_rejected")));
        assert!(!out
            .log()
            .iter()
            .any(|l| l == "connect" || l.starts_with("trusted")));
        assert!(out.log().contains(&format!("unregister {AGENT_PATH}")));
    }

    #[test]
    fn pin_and_passkey_typed_here_reach_the_device() {
        let out = run(
            Script::Pin("0000"),
            Box::new(|prompt, ctl| {
                assert_eq!(*prompt, PairPrompt::EnterPin);
                ctl.answer(PairAnswer::Pin("0000".into()));
            }),
        );
        assert!(out.result.is_ok(), "{:?}", out.result);

        let wrong = run(
            Script::Pin("0000"),
            Box::new(|_, ctl| ctl.answer(PairAnswer::Pin("1234".into()))),
        );
        assert_eq!(
            wrong.result,
            Err(msg("settings.bluetooth.pair_failed_auth"))
        );

        let out = run(
            Script::Passkey(4200),
            Box::new(|prompt, ctl| {
                assert_eq!(*prompt, PairPrompt::EnterPasskey);
                ctl.answer(PairAnswer::Passkey(4200));
            }),
        );
        assert!(out.result.is_ok(), "{:?}", out.result);

        // An answer of the wrong kind is a refusal, not a guess.
        let mismatch = run(
            Script::Passkey(4200),
            Box::new(|_, ctl| ctl.answer(PairAnswer::Accept)),
        );
        assert_eq!(
            mismatch.result,
            Err(msg("settings.bluetooth.pair_rejected"))
        );
    }

    #[test]
    fn keyboard_passkey_is_shown_with_its_progress() {
        let out = run(Script::Keyboard(987654), Box::new(|_, _| {}));
        assert!(out.result.is_ok(), "{:?}", out.result);
        assert_eq!(out.prompts.len(), 7);
        assert_eq!(
            out.prompts[0],
            AgentEvent::Prompt(PairPrompt::TypePasskey {
                passkey: 987654,
                entered: 0
            })
        );
        assert_eq!(
            out.prompts[6],
            AgentEvent::Prompt(PairPrompt::TypePasskey {
                passkey: 987654,
                entered: 6
            })
        );
    }

    #[test]
    fn just_works_authorization_and_already_paired() {
        let out = run(Script::JustWorks, Box::new(|_, _| {}));
        assert!(out.result.is_ok() && out.prompts.is_empty());

        let out = run(
            Script::Authorize,
            Box::new(|prompt, ctl| {
                assert_eq!(*prompt, PairPrompt::Authorize);
                ctl.answer(PairAnswer::Accept);
            }),
        );
        assert!(out.result.is_ok(), "{:?}", out.result);

        let out = run(Script::AlreadyPaired, Box::new(|_, _| {}));
        assert!(out.result.is_ok(), "{:?}", out.result);
        assert!(out.log().contains(&"connect".to_string()));

        let out = run(Script::NoProfiles, Box::new(|_, _| {}));
        assert_eq!(
            out.result,
            Ok(vexel_i18n::tf(
                "settings.bluetooth.paired_only",
                &[("name", "Test Device")]
            ))
        );
    }

    #[test]
    fn cancel_refuses_the_prompt_and_tells_bluez() {
        let out = run(Script::Confirm(5), Box::new(|_, ctl| ctl.cancel()));
        assert_eq!(out.result, Err(msg("settings.bluetooth.pair_cancelled")));
        assert!(out.saw("cancel-pairing"), "{:?}", out.log());
        assert!(!out.log().iter().any(|l| l == "connect"));

        // Cancelled before the worker got to it: BlueZ is never asked to pair.
        let out = run_with(Script::Confirm(5), Box::new(|_, _| {}), |ctl| ctl.cancel());
        assert_eq!(out.result, Err(msg("settings.bluetooth.pair_cancelled")));
        assert!(out.prompts.is_empty());
    }

    #[test]
    fn device_that_gives_up_withdraws_its_question() {
        // The UI never answers; the device cancels while its question is open.
        let out = run(Script::GivesUp(77), Box::new(|_, _| {}));
        assert_eq!(out.result, Err(msg("settings.bluetooth.pair_cancelled")));
        assert_eq!(
            out.prompts,
            [
                AgentEvent::Prompt(PairPrompt::ConfirmPasskey(77)),
                AgentEvent::Withdrawn
            ]
        );
    }

    #[test]
    fn unknown_device_is_reported() {
        let (bluez_end, our_end) = UnixStream::pair().unwrap();
        let guid = zbus::Guid::generate();
        let server = std::thread::spawn(move || {
            Builder::async_io_unix_stream(bluez_end)
                .server(guid)
                .unwrap()
                .p2p()
                .serve_at("/", zbus::fdo::ObjectManager)
                .unwrap()
                .build()
                .unwrap()
        });
        let conn = Builder::async_io_unix_stream(our_end)
            .p2p()
            .build()
            .unwrap();
        let _bluez = server.join().unwrap();
        let notify: Notify = Arc::new(|_| {});
        assert_eq!(
            pair_device_on(&conn, MAC, notify, &PairControl::default()),
            Err(msg("settings.bluetooth.pair_not_found"))
        );
    }

    #[test]
    fn answers_without_a_question_are_dropped() {
        let ctl = PairControl::default();
        ctl.answer(PairAnswer::Accept);
        assert!(ctl.lock().answer.is_none());
        assert!(ctl.expect_answer());
        ctl.answer(PairAnswer::Pin("1".into()));
        assert_eq!(ctl.lock().answer, Some(PairAnswer::Pin("1".into())));
        ctl.cancel();
        assert!(!ctl.expect_answer(), "cancelled: no further questions");
        ctl.reset();
        assert!(ctl.expect_answer());
    }
}
