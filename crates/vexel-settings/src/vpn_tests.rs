//! No VPN is involved here: a stand-in for NetworkManager answers on a private peer-to-peer
//! D-Bus connection and asks the agent for secrets in the steps the real one takes.

use zbus::blocking::connection::Builder;
use zbus::connection::socket::Channel;
use zbus::object_server::SignalEmitter;

use super::*;

const UUID: &str = "01234567-89ab-cdef-0123-456789abcdef";
const PROFILE_PATH: &str = "/org/freedesktop/NetworkManager/Settings/7";
const ACTIVE_PATH: &str = "/org/freedesktop/NetworkManager/ActiveConnection/3";

/// What the stand-in for the server accepts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Server {
    Password(&'static str),
    /// Asks for a code after the password.
    Challenge(&'static str, &'static str),
    /// Repeats a request without any plugin hints.
    AskTwice,
    /// Never answers.
    Silent,
    /// Gives up with this reason.
    Fails(u32),
}

#[derive(Default)]
struct Shared {
    settings: Settings,
    /// What NetworkManager keeps.
    secrets: StringMap,
    log: Vec<String>,
}

type State = Arc<Mutex<Shared>>;

struct FakeSettings;

#[interface(name = "org.freedesktop.NetworkManager.Settings")]
impl FakeSettings {
    fn get_connection_by_uuid(&self, uuid: String) -> zbus::fdo::Result<OwnedObjectPath> {
        if uuid == UUID {
            Ok(ObjectPath::from_static_str_unchecked(PROFILE_PATH).into())
        } else {
            Err(zbus::fdo::Error::Failed("no such connection".into()))
        }
    }
}

fn copy(settings: &Settings) -> Settings {
    let section = |s: &HashMap<String, OwnedValue>| {
        s.iter()
            .map(|(k, v)| (k.clone(), v.try_clone().unwrap()))
            .collect()
    };
    settings
        .iter()
        .map(|(k, s)| (k.clone(), section(s)))
        .collect()
}

struct FakeProfile(State);

#[interface(name = "org.freedesktop.NetworkManager.Settings.Connection")]
impl FakeProfile {
    fn get_settings(&self) -> Settings {
        copy(&self.0.lock().unwrap().settings)
    }

    fn get_secrets(&self, _setting: String) -> Settings {
        let secrets = owned(self.0.lock().unwrap().secrets.clone()).unwrap();
        HashMap::from([("vpn".into(), HashMap::from([("secrets".into(), secrets)]))])
    }

    fn update(&self, mut settings: Settings) {
        let mut st = self.0.lock().unwrap();
        let secrets = settings.get_mut("vpn").and_then(|v| v.remove("secrets"));
        st.log.push("update".into());
        if let Some(secrets) = secrets {
            st.secrets = StringMap::try_from(secrets).unwrap();
            st.log.push("secrets stored".into());
        }
        st.settings = settings;
    }
}

struct FakeAgents(State);

#[interface(name = "org.freedesktop.NetworkManager.AgentManager")]
impl FakeAgents {
    fn register_with_capabilities(&self, id: String, capabilities: u32) {
        let entry = format!("register {id} {capabilities}");
        self.0.lock().unwrap().log.push(entry);
    }
    fn unregister(&self) {
        self.0.lock().unwrap().log.push("unregister".into());
    }
}

struct FakeManager {
    state: State,
    server: Server,
}

impl FakeManager {
    async fn ask(conn: &zbus::Connection, hints: &[&str]) -> zbus::Result<StringMap> {
        let path = ObjectPath::from_static_str_unchecked(PROFILE_PATH);
        let reply = conn
            .call_method(
                None::<&str>,
                AGENT_PATH,
                Some("org.freedesktop.NetworkManager.SecretAgent"),
                "GetSecrets",
                &(Settings::new(), path, "vpn", hints, 1u32),
            )
            .await?;
        Ok(string_map(&reply.body().deserialize()?, "secrets"))
    }

    /// The reason a connection ends with, or `None` when it stands.
    async fn connect(conn: &zbus::Connection, state: &State, server: Server) -> Option<u32> {
        let mut secrets = state.lock().unwrap().secrets.clone();
        let flags = string_map(&state.lock().unwrap().settings, "data")
            .get("password-flags")
            .cloned();
        if secrets.is_empty() || flags.as_deref() != Some(SAVED) {
            match Self::ask(conn, &[]).await {
                Ok(given) => secrets = given,
                Err(_) => return Some(9),
            }
        }
        let (password, code) = match server {
            Server::Fails(reason) => return Some(reason),
            Server::AskTwice => {
                return if Self::ask(conn, &[]).await.is_ok() {
                    None
                } else {
                    Some(9)
                };
            }
            Server::Silent => return std::future::pending().await,
            Server::Password(p) => (p, None),
            Server::Challenge(p, c) => (p, Some(c)),
        };
        while secrets.get("password").map(String::as_str) != Some(password) {
            state.lock().unwrap().log.push("wrong password".into());
            let hints = ["password", "x-vpn-message:A password is required."];
            match Self::ask(conn, &hints).await {
                Ok(given) => secrets = given,
                Err(_) => return Some(9),
            }
        }
        let code = code?;
        let hints = [
            "x-dynamic-challenge-echo:challenge-response",
            "x-vpn-message:Code from your phone",
        ];
        match Self::ask(conn, &hints).await {
            Ok(given) if given.get("challenge-response").is_some_and(|c| c == code) => None,
            Ok(_) => Some(10),
            Err(_) => Some(9),
        }
    }
}

struct FakeActive;

#[interface(name = "org.freedesktop.NetworkManager.Connection.Active")]
impl FakeActive {
    #[zbus(signal)]
    async fn state_changed(e: &SignalEmitter<'_>, state: u32, reason: u32) -> zbus::Result<()>;
}

#[interface(name = "org.freedesktop.NetworkManager")]
impl FakeManager {
    async fn activate_connection(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        _connection: ObjectPath<'_>,
        _device: ObjectPath<'_>,
        _object: ObjectPath<'_>,
    ) -> OwnedObjectPath {
        let (task_conn, state, server) = (conn.clone(), self.state.clone(), self.server);
        conn.executor()
            .spawn(
                async move {
                    let e = SignalEmitter::new(&task_conn, ACTIVE_PATH).unwrap();
                    let _ = FakeActive::state_changed(&e, 1, 1).await;
                    let (state, reason) = match Self::connect(&task_conn, &state, server).await {
                        None => (2, 1),
                        Some(reason) => (4, reason),
                    };
                    let _ = FakeActive::state_changed(&e, state, reason).await;
                },
                "connect",
            )
            .detach();
        ObjectPath::from_static_str_unchecked(ACTIVE_PATH).into()
    }

    async fn deactivate_connection(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        active: ObjectPath<'_>,
    ) {
        self.state
            .lock()
            .unwrap()
            .log
            .push(format!("deactivate {active}"));
        let e = SignalEmitter::new(conn, ACTIVE_PATH).unwrap();
        let _ = FakeActive::state_changed(&e, 4, 2).await;
    }
}

fn settings(data: &[(&str, &str)]) -> Settings {
    let data: StringMap = data
        .iter()
        .chain(&[("connection-type", "password-tls"), ("remote", "vpn:1194")])
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let section = |entries: Vec<(&str, OwnedValue)>| {
        entries
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<HashMap<_, _>>()
    };
    HashMap::from([
        (
            "connection".into(),
            section(vec![
                ("uuid", owned(UUID).unwrap()),
                ("id", owned("Firma").unwrap()),
            ]),
        ),
        (
            "vpn".into(),
            section(vec![
                ("service-type", owned(OPENVPN).unwrap()),
                ("data", owned(data).unwrap()),
            ]),
        ),
        (
            "ipv4".into(),
            section(vec![("method", owned("auto").unwrap())]),
        ),
    ])
}

struct Setup {
    conn: Connection,
    _nm: Connection,
    state: State,
}

fn network_manager(server: Server, settings: Settings, secrets: &[(&str, &str)]) -> Setup {
    let (nm_end, our_end) = Channel::pair();
    let state: State = Arc::new(Mutex::new(Shared {
        settings,
        secrets: secrets
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        log: Vec::new(),
    }));
    let guid = zbus::Guid::generate();
    let served = state.clone();
    let nm = {
        let manager = FakeManager {
            state: served.clone(),
            server,
        };
        Builder::authenticated_socket(nm_end, guid.clone())
            .unwrap()
            .p2p()
            .serve_at(NM_PATH, manager)
            .unwrap()
            .serve_at(SETTINGS_PATH, FakeSettings)
            .unwrap()
            .serve_at(PROFILE_PATH, FakeProfile(served.clone()))
            .unwrap()
            .serve_at(AGENT_MANAGER_PATH, FakeAgents(served))
            .unwrap()
            .build()
            .unwrap()
    };
    let conn = Builder::authenticated_socket(our_end, guid)
        .unwrap()
        .p2p()
        .method_timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    Setup {
        conn,
        _nm: nm,
        state,
    }
}

impl Setup {
    fn connect(&self, login: Option<&Login>) -> Result<(), ConnectError> {
        let quiet: Notify = Arc::new(|_| panic!("nothing to ask"));
        connect_on(&self.conn, UUID, login, quiet, &VpnControl::default())
    }

    fn count(&self, entry: &str) -> usize {
        let st = self.state.lock().unwrap();
        st.log.iter().filter(|l| *l == entry).count()
    }

    fn data(&self) -> StringMap {
        string_map(&self.state.lock().unwrap().settings, "data")
    }
}

fn login(password: &str) -> Login {
    Login {
        username: r"FIRMA\m.muster, x".into(),
        password: password.into(),
        ..Login::default()
    }
}

#[test]
fn the_login_reaches_the_server_and_is_not_kept() {
    let nm = network_manager(
        Server::Password("geheim123456"),
        settings(&[("password-flags", "1")]),
        &[],
    );
    let login = Login {
        code: "123456".into(),
        // Not together with a code.
        remember: true,
        ..login("geheim")
    };
    assert_eq!(nm.connect(Some(&login)), Ok(()));
    let data = nm.data();
    assert_eq!(data["username"], r"FIRMA\m.muster, x");
    assert_eq!(data["password-flags"], NOT_SAVED);
    assert_eq!(data["remote"], "vpn:1194", "the rest stays");
    assert_eq!(nm.count("secrets stored"), 0);
    let profile = Profile::from_settings(&nm.state.lock().unwrap().settings);
    assert!(!profile.all_traffic && profile.needs_login());
    assert_eq!(nm.count("register org.vexel.settings 1"), 1);
    assert_eq!(nm.count("unregister"), 1);
}

#[test]
fn a_wrong_password_is_tried_once() {
    let nm = network_manager(Server::Password("richtig"), settings(&[]), &[]);
    let login = Login {
        remember: true,
        ..login("falsch")
    };
    assert_eq!(nm.connect(Some(&login)), Err(ConnectError::Login));
    assert_eq!(nm.count("wrong password"), 1);
    assert_eq!(nm.count("secrets stored"), 0);
}

#[test]
fn the_agent_never_repeats_a_login_even_without_hints() {
    let nm = network_manager(Server::AskTwice, settings(&[]), &[]);
    assert_eq!(nm.connect(Some(&login("once"))), Err(ConnectError::Login));
}

#[test]
fn cancelled_before_start_leaves_the_profile_alone() {
    let nm = network_manager(Server::Password("x"), settings(&[]), &[]);
    let ctl = VpnControl::default();
    ctl.cancel();
    let result = connect_on(&nm.conn, UUID, Some(&login("x")), Arc::new(|_| {}), &ctl);
    assert_eq!(result, Err(ConnectError::Cancelled));
    assert!(nm.state.lock().unwrap().log.is_empty());
}

#[test]
fn a_password_is_kept_once_it_has_worked() {
    let nm = network_manager(Server::Password("geheim"), settings(&[]), &[]);
    let login = Login {
        remember: true,
        all_traffic: true,
        ..login("geheim")
    };
    assert_eq!(nm.connect(Some(&login)), Ok(()));
    assert_eq!(nm.data()["password-flags"], SAVED);
    let secrets = nm.state.lock().unwrap().secrets.clone();
    assert_eq!(secrets["password"], "geheim");

    // From now on without a login, and the form can change the rest.
    let profile = Profile::from_settings(&nm.state.lock().unwrap().settings);
    assert!(profile.saved && profile.all_traffic && !profile.needs_login());
    assert_eq!(nm.connect(None), Ok(()));
    let only_route = Login {
        remember: true,
        username: login.username.clone(),
        ..Login::default()
    };
    assert_eq!(nm.connect(Some(&only_route)), Ok(()));
    assert!(!Profile::from_settings(&nm.state.lock().unwrap().settings).all_traffic);
    assert_eq!(nm.count("secrets stored"), 1);
}

#[test]
fn a_stored_password_that_no_longer_fits_asks_for_a_login() {
    let nm = network_manager(
        Server::Password("neu"),
        settings(&[("username", "a"), ("password-flags", "0")]),
        &[("password", "alt")],
    );
    assert_eq!(nm.connect(None), Err(ConnectError::Login));
    assert_eq!(nm.count("wrong password"), 1);
}

#[test]
fn a_question_of_the_server_reaches_the_user() {
    let ask = |answer: Option<&'static str>| {
        let nm = network_manager(Server::Challenge("geheim", "4711"), settings(&[]), &[]);
        let ctl = VpnControl::default();
        let (tx, rx) = mpsc::channel();
        let (tx, ui) = (Mutex::new(tx), ctl.clone());
        let notify: Notify = Arc::new(move |challenge| {
            let _ = tx.lock().unwrap().send(challenge);
            ui.answer(answer.map(String::from));
        });
        let result = connect_on(&nm.conn, UUID, Some(&login("geheim")), notify, &ctl);
        (result, rx.try_iter().collect::<Vec<_>>())
    };
    let (result, asked) = ask(Some("4711"));
    assert_eq!(result, Ok(()));
    assert_eq!(
        asked,
        [Challenge {
            text: "Code from your phone".into(),
            echo: true
        }]
    );
    assert_eq!(ask(Some("0000")).0, Err(ConnectError::Login));
    assert_eq!(ask(None).0, Err(ConnectError::Login));
}

#[test]
fn an_attempt_can_be_called_off() {
    let nm = network_manager(Server::Silent, settings(&[]), &[]);
    let ctl = VpnControl::default();
    let ui = ctl.clone();
    let quiet: Notify = Arc::new(|_| {});
    let cancel = std::thread::spawn(move || {
        while ui.lock().target.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        ui.cancel();
    });
    let result = connect_on(&nm.conn, UUID, Some(&login("x")), quiet.clone(), &ctl);
    cancel.join().unwrap();
    assert_eq!(result, Err(ConnectError::Cancelled));
    assert_eq!(nm.count(&format!("deactivate {ACTIVE_PATH}")), 1);

    // Called off before it began.
    let ctl = VpnControl::default();
    ctl.cancel();
    let result = connect_on(&nm.conn, UUID, Some(&login("x")), quiet, &ctl);
    assert_eq!(result, Err(ConnectError::Cancelled));
}

#[test]
fn a_failure_says_what_went_wrong() {
    let nm = network_manager(Server::Fails(6), settings(&[]), &[]);
    let failed = |key: &str| Err(ConnectError::Failed(msg(key)));
    assert_eq!(nm.connect(Some(&login("x"))), failed("err_timeout"));
    let locked = Login {
        key_password: "x".into(),
        ..login("x")
    };
    let nm = network_manager(Server::Fails(4), settings(&[]), &[]);
    assert_eq!(nm.connect(Some(&login("x"))), failed("err_connect"));
    assert_eq!(nm.connect(Some(&locked)), failed("err_key_password"));
    let quiet: Notify = Arc::new(|_| {});
    let unknown = connect_on(&nm.conn, "u", None, quiet, &VpnControl::default());
    assert!(matches!(unknown, Err(ConnectError::Failed(e)) if e.contains("no such connection")));
}

#[test]
fn hints_tell_a_first_request_from_a_refusal() {
    let read = |hints: &[&str]| {
        let hints: Vec<String> = hints.iter().map(|h| h.to_string()).collect();
        read_request(&hints)
    };
    assert_eq!(read(&[]), Request::Login);
    assert_eq!(
        read(&["password", "x-vpn-message:Again"]),
        Request::Rejected
    );
    assert_eq!(
        read(&[
            "x-vpn-message:PIN?",
            "x-dynamic-challenge:challenge-response"
        ]),
        Request::Challenge {
            key: "challenge-response".into(),
            challenge: Challenge {
                text: "PIN?".into(),
                echo: false
            }
        }
    );
}
