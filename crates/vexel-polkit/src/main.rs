mod dialog;
mod helper;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use zbus::blocking::Connection;
use zbus::interface;
use zbus::zvariant::{OwnedValue, Value};

use crate::dialog::{show_auth_prompt, AuthPromptRequest, PromptOutcome};
use crate::helper::{authenticate_with_helper, current_session_id, username_for_uid};

const AGENT_OBJECT_PATH: &str = "/org/vexel/PolkitAgent";

type Identity = (String, HashMap<String, OwnedValue>);

struct PolkitAgent {
    active_cancels: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
}

#[interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl PolkitAgent {
    fn begin_authentication(
        &self,
        action_id: String,
        message: String,
        _icon_name: String,
        _details: HashMap<String, String>,
        cookie: String,
        identities: Vec<Identity>,
    ) -> zbus::fdo::Result<()> {
        info!(action = %action_id, "Polkit BeginAuthentication received");

        // Resolve preferred target username from identities list (usually unix-user)
        let uid = identities
            .iter()
            .find_map(|(kind, props)| {
                if kind == "unix-user" {
                    props.get("uid").and_then(|v| u32::try_from(v).ok())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| unsafe { libc::getuid() });
        let username = username_for_uid(uid);

        let cancel_flag = Arc::new(AtomicBool::new(false));
        {
            if let Ok(mut map) = self.active_cancels.lock() {
                map.insert(cookie.clone(), cancel_flag.clone());
            }
        }

        let mut error_hint = String::new();
        let result = loop {
            if cancel_flag.load(Ordering::Relaxed) {
                break Err(zbus::fdo::Error::Failed("Authentication cancelled".into()));
            }
            let prompt_req = AuthPromptRequest {
                action_id: action_id.clone(),
                message: message.clone(),
                username: username.clone(),
                error_hint: error_hint.clone(),
            };
            match show_auth_prompt(prompt_req, cancel_flag.clone()) {
                PromptOutcome::Cancelled => {
                    break Err(zbus::fdo::Error::Failed("Authentication dismissed".into()));
                }
                PromptOutcome::Submitted(pw) => {
                    match authenticate_with_helper(&username, &cookie, &pw) {
                        Ok(()) => {
                            info!(action = %action_id, user = %username, "Polkit authentication succeeded");
                            break Ok(());
                        }
                        Err(err) => {
                            warn!(error = %err, "Polkit authentication attempt failed");
                            error_hint = err;
                        }
                    }
                }
            }
        };

        if let Ok(mut map) = self.active_cancels.lock() {
            map.remove(&cookie);
        }
        result
    }

    fn cancel_authentication(&self, cookie: String) -> zbus::fdo::Result<()> {
        if let Ok(map) = self.active_cancels.lock() {
            if let Some(flag) = map.get(&cookie) {
                flag.store(true, Ordering::Relaxed);
            }
        }
        Ok(())
    }
}

fn register_with_authority(conn: &Connection) -> Result<(), String> {
    let proxy = zbus::blocking::Proxy::new(
        conn,
        "org.freedesktop.PolicyKit1",
        "/org/freedesktop/PolicyKit1/Authority",
        "org.freedesktop.PolicyKit1.Authority",
    )
    .map_err(|e| format!("Authority proxy error: {e}"))?;

    let (subject_kind, subject_details): (&str, HashMap<&str, Value<'_>>) =
        if let Some(sid) = current_session_id() {
            let mut m = HashMap::new();
            m.insert("session-id", Value::from(sid));
            ("unix-session", m)
        } else {
            let mut m = HashMap::new();
            m.insert("pid", Value::from(std::process::id()));
            m.insert("start-time", Value::from(0u64));
            ("unix-process", m)
        };

    let locale = std::env::var("LANG").unwrap_or_else(|_| "de_DE.UTF-8".to_string());
    let subject = (subject_kind, subject_details);

    proxy
        .call::<_, _, ()>(
            "RegisterAuthenticationAgent",
            &(subject, locale.as_str(), AGENT_OBJECT_PATH),
        )
        .map_err(|e| format!("RegisterAuthenticationAgent failed: {e}"))?;

    Ok(())
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    if std::env::args().any(|a| a == "--test-dialog") {
        let user = username_for_uid(unsafe { libc::getuid() });
        let outcome = show_auth_prompt(
            AuthPromptRequest {
                action_id: "org.vexel.admin.test".into(),
                message: "Systemänderungen erfordern Administratorrechte.".into(),
                username: user,
                error_hint: String::new(),
            },
            Arc::new(AtomicBool::new(false)),
        );
        info!(?outcome, "test dialog finished");
        return;
    }

    let conn = match Connection::system() {
        Ok(c) => c,
        Err(e) => {
            error!("Failed to connect to system D-Bus: {e}");
            std::process::exit(1);
        }
    };

    let agent = PolkitAgent {
        active_cancels: Arc::new(Mutex::new(HashMap::new())),
    };

    if let Err(e) = conn.object_server().at(AGENT_OBJECT_PATH, agent) {
        error!("Failed to export Polkit agent interface: {e}");
        std::process::exit(1);
    }

    if let Err(e) = register_with_authority(&conn) {
        warn!("{e} (Polkit daemon evtl. nicht aktiv — Agent bleibt im Standby)");
    } else {
        info!(path = AGENT_OBJECT_PATH, "vexel-polkit registered with PolicyKit1 Authority");
    }

    // Keep the D-Bus service alive quietly (zero CPU wakeups while idle!)
    loop {
        std::thread::park();
    }
}
