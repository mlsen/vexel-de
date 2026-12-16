//! `xdg-desktop-portal-vexel`: VEXEL backend for xdg-desktop-portal. Implements
//! `org.freedesktop.impl.portal.FileChooser` by running `vexel-files --choose …` and reading
//! its answer from stdout. D-Bus activated; exits after a minute without requests.

mod chooser;
mod portal;

use std::sync::Arc;
use std::time::Duration;

use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use crate::portal::{Activity, FileChooser};

const BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.vexel";
const OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";
const IDLE_EXIT: Duration = Duration::from_secs(60);
const IDLE_POLL: Duration = Duration::from_secs(5);

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let activity = Arc::new(Activity::new());
    let chooser = FileChooser {
        activity: activity.clone(),
    };
    let conn = match zbus::blocking::connection::Builder::session()
        .and_then(|b| b.serve_at(OBJECT_PATH, chooser))
        .and_then(|b| b.name(BUS_NAME))
        .and_then(|b| b.build())
    {
        Ok(conn) => conn,
        Err(e) => {
            error!(error = %e, "cannot claim {BUS_NAME} on the session bus");
            std::process::exit(1);
        }
    };
    info!("{BUS_NAME} ready");

    // zbus dispatches on its own executor thread; this one only watches for idleness.
    loop {
        std::thread::sleep(IDLE_POLL);
        if activity.idle_for() >= IDLE_EXIT {
            break;
        }
    }
    // Give the name back first so the bus activates a fresh instance for the next call,
    // then let a call that slipped in meanwhile finish.
    let _ = conn.release_name(BUS_NAME);
    while activity.in_flight() > 0 {
        std::thread::sleep(Duration::from_millis(200));
    }
    info!("idle for {}s, exiting", IDLE_EXIT.as_secs());
}
