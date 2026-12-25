//! Connecting VPN profiles that need a login, over NetworkManager's D-Bus API.
//!
//! `nmcli connection up` is not enough: it answers every question with the same password,
//! also after the server turned it down, and a company account is locked after a few wrong
//! ones. The secret agent here gives each secret once. It also passes on what a server asks
//! after the password (a one-time code), and secrets never show up on a command line.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::interface;
use zbus::message::Type;
use zbus::proxy::CacheProperties;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const SETTINGS: &str = "org.freedesktop.NetworkManager.Settings";
const PROFILE: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const AGENT_MANAGER_PATH: &str = "/org/freedesktop/NetworkManager/AgentManager";
const AGENT_MANAGER: &str = "org.freedesktop.NetworkManager.AgentManager";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
/// NetworkManager calls every agent at this path.
const AGENT_PATH: &str = "/org/freedesktop/NetworkManager/SecretAgent";
const AGENT_ID: &str = "org.vexel.settings";
/// `NM_SECRET_AGENT_CAPABILITY_VPN_HINTS`: without it no question of a server gets here.
const AGENT_VPN_HINTS: u32 = 1;
const OPENVPN: &str = "org.freedesktop.NetworkManager.openvpn";

const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// NetworkManager gives up by itself after a minute without progress; this also covers the
/// time somebody looks for their phone.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(300);

/// `NMSettingSecretFlags`
const SAVED: &str = "0";
const NOT_SAVED: &str = "2";

type Settings = HashMap<String, HashMap<String, OwnedValue>>;
type StringMap = HashMap<String, String>;

fn msg(key: &str) -> String {
    vexel_i18n::t(&format!("settings.vpn.{key}"))
}

/// What the login form has to know about a profile.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profile {
    pub uuid: String,
    pub name: String,
    /// The settings below are known only for OpenVPN.
    pub openvpn: bool,
    /// The server wants a user name and a password.
    pub user_pass: bool,
    /// The private key is locked with a password.
    pub key_password: bool,
    pub username: String,
    /// NetworkManager keeps the passwords.
    pub saved: bool,
    /// Everything goes through the tunnel, not only the networks behind it.
    pub all_traffic: bool,
}

impl Profile {
    /// Connecting takes something only the user knows.
    pub fn needs_login(&self) -> bool {
        self.openvpn
            && ((self.user_pass && self.username.is_empty())
                || ((self.user_pass || self.key_password) && !self.saved))
    }

    fn from_settings(settings: &Settings) -> Self {
        let text = |section: &str, key: &str| {
            settings
                .get(section)
                .and_then(|s| s.get(key))
                .and_then(|v| v.downcast_ref::<&str>().ok())
                .unwrap_or_default()
                .to_string()
        };
        let data = string_map(settings, "data");
        let is_set = |key: &str| data.get(key).is_some_and(|v| !v.is_empty());
        let kept = |key: &str| data.get(key).is_none_or(|flags| flags == SAVED);
        let user_pass = data
            .get("connection-type")
            .is_some_and(|t| t.starts_with("password"));
        let key_password = is_set("cert-pass-flags");
        let split = settings
            .get("ipv4")
            .and_then(|s| s.get("never-default"))
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false);
        Self {
            uuid: text("connection", "uuid"),
            name: text("connection", "id"),
            openvpn: text("vpn", "service-type") == OPENVPN,
            user_pass,
            key_password,
            username: data.get("username").cloned().unwrap_or_default(),
            saved: (!user_pass || kept("password-flags"))
                && (!key_password || kept("cert-pass-flags")),
            all_traffic: !split,
        }
    }
}

fn string_map(settings: &Settings, key: &str) -> StringMap {
    settings
        .get("vpn")
        .and_then(|vpn| vpn.get(key))
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| StringMap::try_from(v).ok())
        .unwrap_or_default()
}

fn owned<'a>(value: impl Into<Value<'a>>) -> Result<OwnedValue, String> {
    OwnedValue::try_from(value.into()).map_err(|e| e.to_string())
}

/// What was typed into the form.
#[derive(Clone, Default)]
pub struct Login {
    pub username: String,
    /// Empty: NetworkManager has it.
    pub password: String,
    /// Appended to the password: how Sophos and others take a one-time code.
    pub code: String,
    pub key_password: String,
    pub remember: bool,
    pub all_traffic: bool,
}

impl Login {
    /// The next login needs another code, so there is no use in keeping this one.
    fn keep(&self) -> bool {
        self.remember && self.code.is_empty()
    }

    fn secrets(&self) -> StringMap {
        let mut secrets = StringMap::new();
        if !self.password.is_empty() {
            let password = format!("{}{}", self.password, self.code);
            secrets.insert("password".into(), password);
        }
        if !self.key_password.is_empty() {
            secrets.insert("cert-pass".into(), self.key_password.clone());
        }
        secrets
    }
}

/// Writes user name, route and secret flags of `login` into the profile. Returns whether
/// that changed anything.
fn apply_login(settings: &mut Settings, login: &Login, saved: bool) -> Result<bool, String> {
    let before = Profile::from_settings(settings);
    let mut data = string_map(settings, "data");
    let old_data = data.clone();
    let flags = if saved { SAVED } else { NOT_SAVED };
    if before.user_pass {
        data.insert("username".into(), login.username.trim().to_string());
        data.insert("password-flags".into(), flags.into());
    }
    if before.key_password {
        data.insert("cert-pass-flags".into(), flags.into());
    }
    let changed = data != old_data || before.all_traffic != login.all_traffic;
    settings
        .entry("vpn".into())
        .or_default()
        .insert("data".into(), owned(data)?);
    if before.all_traffic != login.all_traffic {
        for ip in ["ipv4", "ipv6"] {
            settings
                .entry(ip.into())
                .or_default()
                .insert("never-default".into(), owned(!login.all_traffic)?);
        }
    }
    Ok(changed)
}

// -----------------------------------------------------------------------------
// The questions
// -----------------------------------------------------------------------------

#[derive(Default)]
struct ControlState {
    waiting: bool,
    /// `None` inside: the user does not want to answer.
    answer: Option<Option<String>>,
    waker: Option<Waker>,
    cancelled: bool,
    /// The connection being brought up, to call it off.
    target: Option<(Connection, OwnedObjectPath)>,
}

/// The page's hand on a connection attempt that runs on its own thread.
#[derive(Clone, Default)]
pub struct VpnControl(Arc<Mutex<ControlState>>);

impl VpnControl {
    fn lock(&self) -> MutexGuard<'_, ControlState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The reply to the question of the server. Ignored when there is none.
    pub fn answer(&self, answer: Option<String>) {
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

    pub fn cancel(&self) {
        let target = {
            let mut st = self.lock();
            st.cancelled = true;
            st.target.take()
        };
        self.answer(None);
        if let Some((conn, active)) = target {
            // Not on the caller's thread: that is the UI.
            let _ = std::thread::Builder::new()
                .name("vexel-vpn-cancel".into())
                .spawn(move || deactivate(&conn, &active));
        }
    }

    fn cancelled(&self) -> bool {
        self.lock().cancelled
    }

    fn expect_answer(&self) -> bool {
        let mut st = self.lock();
        st.answer = None;
        st.waiting = !st.cancelled;
        st.waiting
    }
}

struct AnswerFuture(VpnControl);

impl Future for AnswerFuture {
    type Output = Option<String>;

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

/// The server asks for something after the password, in its own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Challenge {
    pub text: String,
    /// The answer is no secret and may be shown.
    pub echo: bool,
}

pub type Notify = Arc<dyn Fn(Challenge) + Send + Sync>;

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.NetworkManager.SecretAgent")]
enum AgentError {
    #[zbus(error)]
    ZBus(zbus::Error),
    NoSecrets(String),
    UserCanceled(String),
}

#[derive(Debug, PartialEq, Eq)]
enum Request {
    /// Hand over what was typed into the form.
    Login,
    Challenge {
        key: String,
        challenge: Challenge,
    },
    /// The plugin comes back for a secret it got already: it was wrong.
    Rejected,
}

fn read_request(hints: &[String]) -> Request {
    let text = hints
        .iter()
        .find_map(|h| h.strip_prefix("x-vpn-message:"))
        .unwrap_or_default();
    for hint in hints {
        let echo = hint.strip_prefix("x-dynamic-challenge-echo:");
        if let Some(key) = echo.or_else(|| hint.strip_prefix("x-dynamic-challenge:")) {
            return Request::Challenge {
                key: key.to_string(),
                challenge: Challenge {
                    text: text.to_string(),
                    echo: echo.is_some(),
                },
            };
        }
    }
    // Only a plugin that is connecting already sends hints. It was started with
    // everything there is.
    if hints.is_empty() {
        Request::Login
    } else {
        Request::Rejected
    }
}

struct Agent {
    /// Nothing is said about any other connection.
    connection: OwnedObjectPath,
    secrets: Mutex<StringMap>,
    /// The login was turned down, or there was none to give.
    rejected: Arc<Mutex<bool>>,
    notify: Notify,
    ctl: VpnControl,
}

impl Agent {
    fn reject(&self) -> AgentError {
        *self.rejected.lock().unwrap_or_else(|e| e.into_inner()) = true;
        AgentError::NoSecrets("no other secrets".into())
    }
}

#[interface(name = "org.freedesktop.NetworkManager.SecretAgent")]
impl Agent {
    async fn get_secrets(
        &self,
        _connection: Settings,
        connection_path: ObjectPath<'_>,
        setting_name: String,
        hints: Vec<String>,
        _flags: u32,
    ) -> Result<Settings, AgentError> {
        if connection_path != *self.connection || setting_name != "vpn" {
            return Err(AgentError::NoSecrets("not ours".into()));
        }
        if self.ctl.cancelled() {
            return Err(AgentError::UserCanceled("cancelled".into()));
        }
        let secrets = match read_request(&hints) {
            Request::Login => {
                // Some plugins retry with empty hints, too. Never send the
                // same credentials twice during one connection attempt.
                let mut pending = self.secrets.lock().unwrap_or_else(|e| e.into_inner());
                if pending.is_empty() {
                    return Err(self.reject());
                }
                std::mem::take(&mut *pending)
            }
            Request::Rejected => return Err(self.reject()),
            Request::Challenge { key, challenge } => {
                let cancelled = || AgentError::UserCanceled("cancelled".into());
                if !self.ctl.expect_answer() {
                    return Err(cancelled());
                }
                (self.notify)(challenge);
                let answer = AnswerFuture(self.ctl.clone()).await;
                HashMap::from([(key, answer.ok_or_else(cancelled)?)])
            }
        };
        let secrets = owned(secrets).map_err(AgentError::NoSecrets)?;
        let vpn = HashMap::from([("secrets".to_string(), secrets)]);
        Ok(HashMap::from([("vpn".to_string(), vpn)]))
    }

    fn cancel_get_secrets(&self, connection_path: ObjectPath<'_>, _setting_name: String) {
        if connection_path == *self.connection {
            self.ctl.answer(None);
        }
    }

    /// Nothing is kept here: NetworkManager stores what is to be remembered.
    fn save_secrets(&self, _connection: Settings, _connection_path: ObjectPath<'_>) {}

    fn delete_secrets(&self, _connection: Settings, _connection_path: ObjectPath<'_>) {}
}

// -----------------------------------------------------------------------------
// NetworkManager
// -----------------------------------------------------------------------------

fn proxy<'a>(conn: &'a Connection, path: &str, iface: &'static str) -> zbus::Result<Proxy<'a>> {
    zbus::blocking::proxy::Builder::<Proxy<'a>>::new(conn)
        .destination(NM)?
        .path(path.to_string())?
        .interface(iface)?
        .cache_properties(CacheProperties::No)
        .build()
}

fn deactivate(conn: &Connection, active: &OwnedObjectPath) {
    if let Ok(nm) = proxy(conn, NM_PATH, NM) {
        let _ = nm.call::<_, _, ()>("DeactivateConnection", &(active,));
    }
}

fn dbus_error(e: zbus::Error) -> String {
    let detail = match e {
        zbus::Error::MethodError(name, text, _) => text.unwrap_or_else(|| name.to_string()),
        other => other.to_string(),
    };
    vexel_i18n::tf("settings.vpn.err_failed", &[("detail", &detail)])
}

fn system_bus() -> Result<Connection, String> {
    zbus::blocking::connection::Builder::system()
        .and_then(|b| b.method_timeout(CALL_TIMEOUT).build())
        .map_err(dbus_error)
}

fn profile_path(conn: &Connection, uuid: &str) -> zbus::Result<OwnedObjectPath> {
    proxy(conn, SETTINGS_PATH, SETTINGS)?.call("GetConnectionByUuid", &(uuid,))
}

fn read_settings(conn: &Connection, path: &OwnedObjectPath) -> zbus::Result<Settings> {
    proxy(conn, path.as_str(), PROFILE)?.call("GetSettings", &())
}

/// Reads the profile `uuid`.
pub fn load(uuid: &str) -> Result<Profile, String> {
    let conn = system_bus()?;
    let path = profile_path(&conn, uuid).map_err(dbus_error)?;
    let settings = read_settings(&conn, &path).map_err(dbus_error)?;
    Ok(Profile::from_settings(&settings))
}

/// Certificates and keys that were stored when `uuid` was imported here. They are of no use
/// without the profile.
pub fn imported_files(uuid: &str) -> Vec<PathBuf> {
    let settings = system_bus().ok().and_then(|conn| {
        let path = profile_path(&conn, uuid).ok()?;
        read_settings(&conn, &path).ok()
    });
    let mut files: Vec<PathBuf> = settings
        .map(|s| string_map(&s, "data"))
        .unwrap_or_default()
        .into_values()
        .map(PathBuf::from)
        .filter(|p| crate::vpn_import::own_certificate(p))
        .collect();
    files.sort();
    files.dedup();
    files
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    /// User name, password or code are wrong or missing.
    Login,
    Cancelled,
    Failed(String),
}

fn failed(e: zbus::Error) -> ConnectError {
    ConnectError::Failed(dbus_error(e))
}

/// `NMActiveConnectionStateReason`. A wrong key password is no reason of its own: OpenVPN
/// just ends.
fn state_error(reason: u32, key_password: bool) -> ConnectError {
    let key = match reason {
        2 => return ConnectError::Cancelled,
        9 | 10 => return ConnectError::Login,
        3 => "err_offline",
        5 => "err_ip_config",
        6 | 7 => "err_timeout",
        8 => "err_service",
        _ if key_password => "err_key_password",
        _ => "err_connect",
    };
    ConnectError::Failed(msg(key))
}

/// Connects `uuid`. `login` is what the form holds; without it the profile stays as it is
/// and has to have all it needs. Blocks until the connection stands or has failed.
pub fn connect(
    uuid: &str,
    login: Option<&Login>,
    notify: Notify,
    ctl: &VpnControl,
) -> Result<(), ConnectError> {
    let conn = system_bus().map_err(ConnectError::Failed)?;
    let result = connect_on(&conn, uuid, login, notify, ctl);
    // Also ends the thread that listens for signals.
    let _ = conn.close();
    result
}

fn connect_on(
    conn: &Connection,
    uuid: &str,
    login: Option<&Login>,
    notify: Notify,
    ctl: &VpnControl,
) -> Result<(), ConnectError> {
    if ctl.cancelled() {
        return Err(ConnectError::Cancelled);
    }
    let path = profile_path(conn, uuid).map_err(failed)?;
    let profile = proxy(conn, path.as_str(), PROFILE).map_err(failed)?;
    if let Some(login) = login {
        let mut settings = read_settings(conn, &path).map_err(failed)?;
        // A new password is stored once it has proven right. Until then NetworkManager is
        // to ask for it.
        let typed = !login.password.is_empty() || !login.key_password.is_empty();
        let saved = Profile::from_settings(&settings).saved && !typed && login.keep();
        if apply_login(&mut settings, login, saved).map_err(ConnectError::Failed)? {
            if ctl.cancelled() {
                return Err(ConnectError::Cancelled);
            }
            profile
                .call::<_, _, ()>("Update", &(&settings,))
                .map_err(failed)?;
        }
    }

    let rejected = Arc::new(Mutex::new(false));
    let agent = Agent {
        connection: path.clone(),
        secrets: Mutex::new(login.map(Login::secrets).unwrap_or_default()),
        rejected: rejected.clone(),
        notify,
        ctl: ctl.clone(),
    };
    conn.object_server().at(AGENT_PATH, agent).map_err(failed)?;
    let key_password = login.is_some_and(|l| !l.key_password.is_empty());
    let agents = proxy(conn, AGENT_MANAGER_PATH, AGENT_MANAGER).map_err(failed)?;
    let result = agents
        .call::<_, _, ()>("RegisterWithCapabilities", &(AGENT_ID, AGENT_VPN_HINTS))
        .map_err(failed)
        .and_then(|()| activate(conn, &path, key_password, ctl));
    let _ = agents.call::<_, _, ()>("Unregister", &());
    let _ = conn.object_server().remove::<Agent, _>(AGENT_PATH);
    ctl.lock().target = None;

    if ctl.cancelled() {
        return Err(ConnectError::Cancelled);
    }
    if let Err(e) = result {
        let rejected = *rejected.lock().unwrap_or_else(|e| e.into_inner());
        return Err(if rejected { ConnectError::Login } else { e });
    }
    if let Some(login) =
        login.filter(|l| l.keep() && (!l.password.is_empty() || !l.key_password.is_empty()))
    {
        store_secrets(conn, &path, login).map_err(ConnectError::Failed)?;
    }
    Ok(())
}

/// Has NetworkManager keep the passwords of `login`, which have just worked.
fn store_secrets(conn: &Connection, path: &OwnedObjectPath, login: &Login) -> Result<(), String> {
    let profile = proxy(conn, path.as_str(), PROFILE).map_err(dbus_error)?;
    let mut settings = read_settings(conn, path).map_err(dbus_error)?;
    // An update with secrets replaces all of them.
    let mut secrets = profile
        .call::<_, _, Settings>("GetSecrets", &("vpn",))
        .map(|s| string_map(&s, "secrets"))
        .unwrap_or_default();
    secrets.extend(login.secrets());
    apply_login(&mut settings, login, true)?;
    settings
        .entry("vpn".into())
        .or_default()
        .insert("secrets".into(), owned(secrets)?);
    profile
        .call::<_, _, ()>("Update", &(&settings,))
        .map_err(dbus_error)
}

fn activate(
    conn: &Connection,
    path: &OwnedObjectPath,
    key_password: bool,
    ctl: &VpnControl,
) -> Result<(), ConnectError> {
    if ctl.cancelled() {
        return Err(ConnectError::Cancelled);
    }
    // Listen first: a connection can be over before the call that starts it returns.
    let rule = zbus::MatchRule::builder()
        .msg_type(Type::Signal)
        .interface(ACTIVE)
        .and_then(|b| b.member("StateChanged"))
        .map_err(failed)?
        .build();
    let signals = MessageIterator::for_match_rule(rule, conn, Some(64)).map_err(failed)?;
    let (tx, states) = mpsc::channel();
    std::thread::Builder::new()
        .name("vexel-vpn-state".into())
        .spawn(move || {
            for message in signals {
                let Ok(message) = message else { break };
                let path = message.header().path().map(|p| p.to_string());
                let Ok((state, reason)) = message.body().deserialize::<(u32, u32)>() else {
                    continue;
                };
                if tx.send((path, state, reason)).is_err() {
                    break;
                }
            }
        })
        .map_err(|e| ConnectError::Failed(e.to_string()))?;

    let nm = proxy(conn, NM_PATH, NM).map_err(failed)?;
    let none = ObjectPath::from_static_str_unchecked("/");
    let active: OwnedObjectPath = nm
        .call("ActivateConnection", &(path, &none, &none))
        .map_err(failed)?;
    ctl.lock().target = Some((conn.clone(), active.clone()));
    if ctl.cancelled() {
        deactivate(conn, &active);
        return Err(ConnectError::Cancelled);
    }

    let deadline = Instant::now() + CONNECT_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match states.recv_timeout(left) {
            Ok((from, state, reason)) if from.as_deref() == Some(active.as_str()) => match state {
                2 => return Ok(()),
                4 => return Err(state_error(reason, key_password)),
                _ => {}
            },
            Ok(_) => {}
            Err(e) => {
                deactivate(conn, &active);
                return Err(ConnectError::Failed(msg(match e {
                    RecvTimeoutError::Timeout => "err_timeout",
                    RecvTimeoutError::Disconnected => "err_connect",
                })));
            }
        }
    }
}

#[cfg(test)]
#[path = "vpn_tests.rs"]
mod tests;
