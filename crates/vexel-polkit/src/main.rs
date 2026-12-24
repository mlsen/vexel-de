mod dialog;
mod helper;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use zbus::blocking::Connection;
use zbus::interface;
use zbus::zvariant::{OwnedValue, Value};

use crate::dialog::{show_auth_prompt, AuthPromptRequest, PromptOutcome};
use crate::helper::{authenticate_with_helper, current_session_id, username_for_uid};

const AGENT_OBJECT_PATH: &str = "/org/vexel/PolkitAgent";

type Identity = (String, HashMap<String, OwnedValue>);

#[derive(zbus::DBusError, Debug)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error")]
enum PolkitError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Cancelled(String),
}

struct ThreadResultFuture<T> {
    state: Arc<Mutex<(Option<T>, Option<Waker>)>>,
}

impl<T> Future for ThreadResultFuture<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = self.state.lock().unwrap();
        if let Some(val) = guard.0.take() {
            Poll::Ready(val)
        } else {
            guard.1 = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

struct PolkitAgent {
    active_cancels: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
}

#[interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl PolkitAgent {
    async fn begin_authentication(
        &self,
        action_id: String,
        message: String,
        _icon_name: String,
        _details: HashMap<String, String>,
        cookie: String,
        identities: Vec<Identity>,
    ) -> Result<(), PolkitError> {
        info!(action = %action_id, "Polkit BeginAuthentication received");

        // Prefer the current session user if listed in identities, otherwise first unix-user.
        let current_uid = unsafe { libc::getuid() };
        let user_uids: Vec<u32> = identities
            .iter()
            .filter_map(|(kind, props)| {
                if kind == "unix-user" {
                    props.get("uid").and_then(|v| u32::try_from(v).ok())
                } else {
                    None
                }
            })
            .collect();
        let uid = if user_uids.contains(&current_uid) {
            current_uid
        } else {
            user_uids.first().copied().unwrap_or(current_uid)
        };
        let username = username_for_uid(uid);

        let cancel_flag = Arc::new(AtomicBool::new(false));
        {
            if let Ok(mut map) = self.active_cancels.lock() {
                map.insert(cookie.clone(), cancel_flag.clone());
            }
        }

        let user_for_auth = username.clone();
        let cookie_for_auth = cookie.clone();
        let action_for_log = action_id.clone();
        let prompt_req = AuthPromptRequest {
            action_id: action_id.clone(),
            message: message.clone(),
            username: username.clone(),
            error_hint: String::new(),
        };

        // Run the Wayland dialog on a dedicated thread so zbus can concurrently dispatch
        // CancelAuthentication calls while the prompt is open!
        let state: Arc<Mutex<(Option<PromptOutcome>, Option<Waker>)>> =
            Arc::new(Mutex::new((None, None)));
        let state_bg = state.clone();
        let cancel_bg = cancel_flag.clone();
        let spawn_res = std::thread::Builder::new()
            .name("vexel-polkit-dialog".into())
            .spawn(move || {
                struct ResolveGuard(Arc<Mutex<(Option<PromptOutcome>, Option<Waker>)>>);
                impl Drop for ResolveGuard {
                    fn drop(&mut self) {
                        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.0.is_none() {
                            guard.0 = Some(PromptOutcome::Cancelled);
                            if let Some(waker) = guard.1.take() {
                                waker.wake();
                            }
                        }
                    }
                }
                let _guard = ResolveGuard(state_bg.clone());
                let outcome = show_auth_prompt(
                    prompt_req,
                    cancel_bg,
                    Arc::new(move |pw: &str, on_info: &dyn Fn(String)| {
                        let res =
                            authenticate_with_helper(&user_for_auth, &cookie_for_auth, pw, on_info);
                        if res.is_ok() {
                            info!(action = %action_for_log, user = %user_for_auth, "Polkit authentication succeeded");
                        } else if let Err(ref e) = res {
                            warn!(error = %e, "Polkit authentication attempt failed");
                        }
                        res
                    }),
                );
                // Dialog surface, fonts & glyph caches are dropped now: return the pages so the
                // idle agent goes back to its ~2-3 MiB footprint.
                vexel_ui::mem::trim();
                let mut guard = state_bg.lock().unwrap_or_else(|e| e.into_inner());
                guard.0 = Some(outcome);
                if let Some(waker) = guard.1.take() {
                    waker.wake();
                }
            });
        if let Err(err) = spawn_res {
            warn!(error = %err, "failed to spawn vexel-polkit dialog thread");
            if let Ok(mut map) = self.active_cancels.lock() {
                map.remove(&cookie);
            }
            return Err(PolkitError::Cancelled(format!(
                "failed to spawn auth dialog: {err}"
            )));
        }

        let outcome = ThreadResultFuture { state }.await;
        let result = match outcome {
            PromptOutcome::Authenticated => Ok(()),
            PromptOutcome::Cancelled => {
                Err(PolkitError::Cancelled("Authentication dismissed".into()))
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
        if let Some(sid) = current_session_id(conn) {
            let mut m = HashMap::new();
            m.insert("session-id", Value::from(sid));
            ("unix-session", m)
        } else {
            let mut m = HashMap::new();
            m.insert("pid", Value::from(std::process::id()));
            m.insert("start-time", Value::from(0u64));
            ("unix-process", m)
        };

    let locale = vexel_i18n::polkit_locale();
    let subject = (subject_kind, subject_details);

    proxy
        .call::<_, _, ()>(
            "RegisterAuthenticationAgent",
            &(subject, locale.as_str(), AGENT_OBJECT_PATH),
        )
        .map_err(|e| format!("RegisterAuthenticationAgent failed: {e}"))?;

    Ok(())
}

/// Retries until polkitd accepts the registration (it may not be up yet early at boot).
fn register_until_ok(conn: &Connection) {
    let mut attempt = 0u32;
    loop {
        match register_with_authority(conn) {
            Ok(()) => {
                info!(
                    path = AGENT_OBJECT_PATH,
                    "vexel-polkit registered with PolicyKit1 Authority"
                );
                return;
            }
            Err(e) => {
                if attempt.is_multiple_of(10) {
                    warn!("{e} (retrying)");
                }
                attempt = attempt.saturating_add(1);
                std::thread::sleep(Duration::from_secs(3));
            }
        }
    }
}

fn main() {
    vexel_ui::mem::tune_allocator();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

    if std::env::args().any(|a| a == "--test-dialog") {
        let user = username_for_uid(unsafe { libc::getuid() });
        let outcome = show_auth_prompt(
            AuthPromptRequest {
                action_id: "org.vexel.admin.test".into(),
                message: vexel_i18n::t("polkit.test_message"),
                username: user,
                error_hint: String::new(),
            },
            Arc::new(AtomicBool::new(false)),
            Arc::new(|pw: &str, _: &dyn Fn(String)| {
                std::thread::sleep(std::time::Duration::from_millis(300));
                if pw == "test" {
                    Ok(())
                } else {
                    Err("Test mode: enter 'test'".into())
                }
            }),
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

    register_until_ok(&conn);

    // polkitd forgets its agents when it restarts (package update, `nixos-rebuild switch`);
    // without registering again every later prompt would fail with "no agent" until the
    // next login. The signal iterator blocks, so this costs no idle wakeups.
    let polkitd_restarts = zbus::blocking::fdo::DBusProxy::new(&conn).and_then(|bus| {
        bus.receive_name_owner_changed_with_args(&[(0, "org.freedesktop.PolicyKit1")])
    });
    match polkitd_restarts {
        Ok(changes) => {
            for change in changes {
                let has_new_owner = change
                    .args()
                    .map(|args| args.new_owner().is_some())
                    .unwrap_or(false);
                if has_new_owner {
                    info!("polkitd (re)started, registering the agent again");
                    register_until_ok(&conn);
                }
            }
        }
        Err(e) => warn!("cannot watch for polkitd restarts: {e}"),
    }

    // Keep the D-Bus service alive quietly (zero CPU wakeups while idle!)
    loop {
        std::thread::park();
    }
}
