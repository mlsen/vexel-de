use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;

use std::time::Duration;

use serde_json::Value;
use vexel_protocol::ipc::default_shell_socket_path;

/// Best-effort ping to `vexel-shell` so newly installed/removed `.desktop` entries and icons
/// appear immediately in Start Menu, Quick Launcher, and Taskbar without needing a reload.
fn notify_shell_apps_changed() {
    let sock = default_shell_socket_path();
    if let Ok(mut stream) = UnixStream::connect(sock) {
        let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
        let _ = writeln!(stream, "apps_changed");
        let _ = stream.flush();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    All,
    Internet,
    Development,
    Media,
    System,
    Office,
}

impl Category {
    pub const ALL: &'static [Category] = &[
        Category::All,
        Category::Internet,
        Category::Development,
        Category::Media,
        Category::System,
        Category::Office,
    ];

    pub fn i18n_key(self) -> &'static str {
        match self {
            Category::All => "store.cat.all",
            Category::Internet => "store.cat.internet",
            Category::Development => "store.cat.development",
            Category::Media => "store.cat.media",
            Category::System => "store.cat.system",
            Category::Office => "store.cat.office",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageEntry {
    /// Nixpkgs attribute name, e.g. `ripgrep`, `firefox`, `vscode`
    pub attr: String,
    /// Human-readable display name
    pub name: String,
    /// Package version string (if known)
    pub version: String,
    /// Short one-line description
    pub description: String,
    pub category: Category,
    /// Installed in user's `nix profile` (holds the profile element name/index for removal)
    pub profile_element: Option<String>,
    /// Also present in system PATH / `/run/current-system/sw/bin`
    pub in_system: bool,
}

impl PackageEntry {
    pub fn installed_entry<'a>(
        &self,
        installed: &'a [InstalledProfilePkg],
    ) -> Option<&'a InstalledProfilePkg> {
        let key = self.profile_element.as_ref()?;
        installed
            .iter()
            .find(|p| &p.element_key == key && p.attr == self.attr)
    }

    pub fn is_installed(&self) -> bool {
        self.profile_element.is_some() || self.in_system
    }

    pub fn nix_snippet(&self) -> String {
        format!("pkgs.{}", self.attr)
    }

    pub fn flake_ref(&self) -> String {
        format!("nixpkgs#{}", self.attr)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledProfilePkg {
    /// Profile element key (modern Nix: attr name; legacy Nix: numeric index string)
    pub element_key: String,
    /// Normalized nixpkgs attr (e.g. `ripgrep`)
    pub attr: String,
    pub store_path: String,
    pub active: bool,
}

impl InstalledProfilePkg {
    pub fn managed(&self) -> bool {
        self.store_path == vexel_protocol::VEXEL_MANAGED_NIX_PATH
            && self.element_key.strip_prefix("managed:") == Some(self.attr.as_str())
    }

    pub fn removing_message(&self) -> String {
        let key = if self.managed() {
            "store.status.removing_managed"
        } else {
            "store.status.removing"
        };
        vexel_i18n::tf(key, &[("pkg", &self.attr)])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NixOsConfigMode {
    #[default]
    NotNixOs,
    LiveIso,
    Flake,
    Channels,
    Unconfigured,
}

impl NixOsConfigMode {
    pub fn can_update_system(self) -> bool {
        matches!(self, Self::Flake | Self::Channels)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InstallTarget {
    #[default]
    Profile,
    ManagedSystem,
}

impl InstallTarget {
    pub fn current() -> Self {
        if vexel_protocol::is_vexel_os_managed_available() {
            Self::ManagedSystem
        } else {
            Self::Profile
        }
    }

    fn check(self, current: Self) -> Result<(), String> {
        (self == current)
            .then_some(())
            .ok_or_else(|| vexel_i18n::t("store.err.install_target_changed"))
    }

    pub fn button(self) -> String {
        vexel_i18n::t(match self {
            Self::Profile => "store.btn.install",
            Self::ManagedSystem => "store.btn.install_managed",
        })
    }

    fn installing(self, attr: &str) -> String {
        let key = match self {
            Self::Profile => "store.status.installing",
            Self::ManagedSystem => "store.status.installing_managed",
        };
        vexel_i18n::tf(key, &[("pkg", attr)])
    }

    fn installed(self, attr: &str) -> String {
        let key = match self {
            Self::Profile => "store.status.install_ok",
            Self::ManagedSystem => "store.status.install_managed_ok",
        };
        vexel_i18n::tf(key, &[("pkg", attr)])
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NixSystemInfo {
    pub install_target: InstallTarget,
    pub nix_available: bool,
    pub nix_version: String,
    pub is_nixos: bool,
    pub os_pretty_name: String,
    pub config_mode: NixOsConfigMode,
    pub flake_dir: String,
    pub nixpkgs_ref: String,
    pub flake_lock_date: String,
    pub generation_count: usize,
    pub current_generation: String,
    pub can_rollback: bool,
    pub store_path_count: usize,
    pub profile_pkg_count: usize,
}

#[derive(Debug, Clone)]
pub enum WorkerCmd {
    RefreshInstalled,
    RefreshSystemInfo,
    CheckUpdates {
        force: bool,
        notify: bool,
    },
    Search(String),
    Install {
        attr: String,
        target: InstallTarget,
    },
    Remove(InstalledProfilePkg),
    RunOnce(String),
    UpgradeAll,
    GarbageCollect,
    SystemUpdate {
        boot_only: bool,
    },
    SystemRollback,
    CheckFirmware,
    RefreshFirmware,
    InstallFirmware {
        device_id: String,
        name: String,
        needs_reboot: bool,
    },
}

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    InstalledLoaded(Vec<InstalledProfilePkg>, HashSet<String>),
    SystemInfoLoaded(NixSystemInfo),
    UpdatesChecked(crate::updates::UpdateCheckReport),
    FirmwareChecked(crate::firmware::FirmwareStatus),
    SearchResults {
        query: String,
        results: Vec<PackageEntry>,
        fallback_error: Option<String>,
    },
    TaskLog(String),
    TaskFinished {
        ok: bool,
        message: String,
    },
}

impl WorkerEvent {
    /// Directory scans belong on the worker alongside the profile query.
    fn installed(list: Vec<InstalledProfilePkg>) -> Self {
        Self::InstalledLoaded(list, detect_system_binaries())
    }
}

impl WorkerCmd {
    /// Commands with a completion event reserve the UI as soon as they are queued.
    fn task_label(&self) -> Option<String> {
        Some(match self {
            Self::RefreshSystemInfo | Self::CheckFirmware => return None,
            Self::RefreshInstalled => vexel_i18n::t("store.status.refreshing"),
            Self::Search(query) => {
                vexel_i18n::tf("store.status.searching", &[("query", query.trim())])
            }
            Self::Install { attr, target } => target.installing(attr),
            Self::RunOnce(attr) => vexel_i18n::tf("store.status.running", &[("pkg", attr)]),
            Self::Remove(package) => package.removing_message(),
            Self::CheckUpdates { .. } => vexel_i18n::t("store.updates.checking"),
            Self::UpgradeAll => vexel_i18n::t("store.status.upgrading"),
            Self::GarbageCollect => vexel_i18n::t("store.status.gc_running"),
            Self::SystemUpdate { boot_only: true } => {
                vexel_i18n::t("store.status.sys_updating_boot")
            }
            Self::SystemUpdate { boot_only: false } => {
                vexel_i18n::t("store.status.sys_updating_switch")
            }
            Self::SystemRollback => vexel_i18n::t("store.status.sys_rolling_back"),
            Self::RefreshFirmware => vexel_i18n::t("store.fw.refreshing"),
            Self::InstallFirmware { name, .. } => {
                vexel_i18n::tf("store.fw.installing", &[("device", name)])
            }
        })
    }

    /// Whether the command changes the system, the profile, the store or a device. Its
    /// programs write their output to this process, so quitting in between would stop them
    /// halfway.
    fn changes_something(&self) -> bool {
        match self {
            WorkerCmd::Install { .. }
            | WorkerCmd::Remove(_)
            | WorkerCmd::UpgradeAll
            | WorkerCmd::GarbageCollect
            | WorkerCmd::SystemUpdate { .. }
            | WorkerCmd::SystemRollback
            | WorkerCmd::InstallFirmware { .. } => true,
            WorkerCmd::RefreshInstalled
            | WorkerCmd::RefreshSystemInfo
            | WorkerCmd::CheckUpdates { .. }
            | WorkerCmd::Search(_)
            | WorkerCmd::RunOnce(_)
            | WorkerCmd::CheckFirmware
            | WorkerCmd::RefreshFirmware => false,
        }
    }
}

/// Counts a change from the moment it is requested until it is done (or dropped).
struct ChangeInProgress(Arc<AtomicUsize>);

impl ChangeInProgress {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count.clone())
    }
}

impl Drop for ChangeInProgress {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Keeps a second Store (say one opened while the first finishes without its window) from
/// starting another change at the same time. Released on drop, or when the process ends.
struct ChangeLock {
    file: Option<fs::File>,
}

impl ChangeLock {
    /// `None` when another Store holds the lock. A lock file that cannot be created does not
    /// keep anyone from working.
    fn acquire(path: Option<&Path>) -> Option<Self> {
        let file = path.and_then(|p| {
            fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(p)
                .ok()
        });
        if let Some(f) = &file {
            // SAFETY: `f` is an open file for the duration of the call.
            let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock {
                return None;
            }
        }
        Some(Self { file })
    }
}

impl Drop for ChangeLock {
    fn drop(&mut self) {
        if let Some(f) = &self.file {
            // Closing alone would not do: a program started by another thread at this very
            // moment still has a copy of the file until it runs.
            // SAFETY: `f` is an open file for the duration of the call.
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

fn change_lock_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .map(|d| PathBuf::from(d).join("vexel-store.lock"))
}

type QueuedCmd = (WorkerCmd, Option<ChangeInProgress>);

pub struct StoreWorker {
    cmd_tx: Sender<QueuedCmd>,
    evt_rx: Receiver<WorkerEvent>,
    wake_rx: Option<UnixStream>,
    changes: Arc<AtomicUsize>,
}

fn wake_ui(wake_tx: &Option<UnixStream>) {
    if let Some(mut s) = wake_tx.as_ref().and_then(|w| w.try_clone().ok()) {
        let _ = s.write_all(b"!");
    }
}

fn send_evt(evt_tx: &Sender<WorkerEvent>, wake_tx: &Option<UnixStream>, ev: WorkerEvent) {
    let _ = evt_tx.send(ev);
    wake_ui(wake_tx);
}

impl StoreWorker {
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<QueuedCmd>();
        let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvent>();
        let (wake_rx, wake_tx) = match UnixStream::pair() {
            Ok((r, w)) => {
                let _ = r.set_nonblocking(true);
                let _ = w.set_nonblocking(true);
                (Some(r), Some(w))
            }
            Err(_) => (None, None),
        };

        let _ = thread::Builder::new()
            .name("vexel-store-worker".into())
            .spawn(move || {
                // Initial async load of installed profile packages + Nix system info
                let installed = query_profile_list();
                send_evt(&evt_tx, &wake_tx, WorkerEvent::installed(installed.clone()));
                let sys = query_nix_system_info(installed.len());
                send_evt(&evt_tx, &wake_tx, WorkerEvent::SystemInfoLoaded(sys));
                // Local metadata only: cheap, and fwupd is D-Bus activated on demand.
                send_evt(
                    &evt_tx,
                    &wake_tx,
                    WorkerEvent::FirmwareChecked(crate::firmware::check_firmware_updates()),
                );

                while let Ok((cmd, change)) = cmd_rx.recv() {
                    // Held until the command is done.
                    let _lock = match change {
                        Some(_) => match ChangeLock::acquire(change_lock_path().as_deref()) {
                            Some(lock) => Some(lock),
                            None => {
                                send_evt(
                                    &evt_tx,
                                    &wake_tx,
                                    WorkerEvent::TaskFinished {
                                        ok: false,
                                        message: vexel_i18n::t("store.err.other_running"),
                                    },
                                );
                                continue;
                            }
                        },
                        None => None,
                    };
                    match cmd {
                        WorkerCmd::RefreshInstalled => {
                            let result = checked_profile_list();
                            let done = match result {
                                Ok(list) => {
                                    let count = list.len();
                                    send_evt(&evt_tx, &wake_tx, WorkerEvent::installed(list));
                                    send_evt(
                                        &evt_tx,
                                        &wake_tx,
                                        WorkerEvent::SystemInfoLoaded(query_nix_system_info(count)),
                                    );
                                    WorkerEvent::TaskFinished {
                                        ok: true,
                                        message: vexel_i18n::t("store.status.refreshed"),
                                    }
                                }
                                Err(message) => WorkerEvent::TaskFinished { ok: false, message },
                            };
                            send_evt(&evt_tx, &wake_tx, done);
                        }
                        WorkerCmd::RefreshSystemInfo => {
                            let list = query_profile_list();
                            send_evt(
                                &evt_tx,
                                &wake_tx,
                                WorkerEvent::SystemInfoLoaded(query_nix_system_info(list.len())),
                            );
                        }
                        WorkerCmd::CheckUpdates { force, notify } => {
                            let mut rep = crate::updates::run_update_check(force);
                            if notify {
                                crate::updates::notify_if_updates(&mut rep, force);
                            }
                            let (ok, message) = if let Some(ref err) = rep.error {
                                (false, err.clone())
                            } else if rep.has_updates() {
                                (
                                    true,
                                    vexel_i18n::tf(
                                        "store.updates.found_summary",
                                        &[
                                            ("sys", &rep.system_updates.len().to_string()),
                                            ("apps", &rep.profile_updates.len().to_string()),
                                        ],
                                    ),
                                )
                            } else {
                                (true, vexel_i18n::t("store.updates.up_to_date"))
                            };
                            send_evt(&evt_tx, &wake_tx, WorkerEvent::UpdatesChecked(rep));
                            send_evt(
                                &evt_tx,
                                &wake_tx,
                                WorkerEvent::FirmwareChecked(
                                    crate::firmware::check_firmware_updates(),
                                ),
                            );
                            send_evt(&evt_tx, &wake_tx, WorkerEvent::TaskFinished { ok, message });
                        }
                        WorkerCmd::Search(query) => {
                            let trimmed = query.trim().to_string();
                            let (results, fallback_error) = match search_nixpkgs(&trimmed) {
                                Ok(results) => (results, None),
                                Err(err) => (search_curated(&trimmed), Some(err)),
                            };
                            send_evt(
                                &evt_tx,
                                &wake_tx,
                                WorkerEvent::SearchResults {
                                    query: trimmed,
                                    results,
                                    fallback_error,
                                },
                            );
                            send_evt(
                                &evt_tx,
                                &wake_tx,
                                WorkerEvent::TaskFinished {
                                    ok: true,
                                    message: String::new(),
                                },
                            );
                        }
                        WorkerCmd::Install { attr, target } => {
                            let res = run_nix_profile_add(&attr, target, &evt_tx);
                            let list = query_profile_list();
                            let count = list.len();
                            send_evt(&evt_tx, &wake_tx, WorkerEvent::installed(list));
                            match res {
                                Ok(trouble) => {
                                    notify_shell_apps_changed();
                                    let done = target.installed(&attr);
                                    send_evt(&evt_tx, &wake_tx, finished_change(done, trouble));
                                }
                                Err(err) => {
                                    send_evt(
                                        &evt_tx,
                                        &wake_tx,
                                        WorkerEvent::TaskFinished {
                                            ok: false,
                                            message: vexel_i18n::tf(
                                                "store.status.action_err",
                                                &[("error", &err)],
                                            ),
                                        },
                                    );
                                }
                            }
                            send_evt(
                                &evt_tx,
                                &wake_tx,
                                WorkerEvent::SystemInfoLoaded(query_nix_system_info(count)),
                            );
                        }
                        WorkerCmd::Remove(package) => {
                            let (res, list) = run_nix_profile_remove(&package, &evt_tx);
                            let count = list.map(|list| {
                                let count = list.len();
                                send_evt(&evt_tx, &wake_tx, WorkerEvent::installed(list));
                                count
                            });
                            match res {
                                Ok(trouble) => {
                                    notify_shell_apps_changed();
                                    let key = if package.managed() {
                                        "store.status.remove_managed_ok"
                                    } else {
                                        "store.status.remove_ok"
                                    };
                                    let done = vexel_i18n::tf(key, &[("pkg", &package.attr)]);
                                    send_evt(&evt_tx, &wake_tx, finished_change(done, trouble));
                                }
                                Err(err) => {
                                    send_evt(
                                        &evt_tx,
                                        &wake_tx,
                                        WorkerEvent::TaskFinished {
                                            ok: false,
                                            message: vexel_i18n::tf(
                                                "store.status.action_err",
                                                &[("error", &err)],
                                            ),
                                        },
                                    );
                                }
                            }
                            if let Some(count) = count {
                                send_evt(
                                    &evt_tx,
                                    &wake_tx,
                                    WorkerEvent::SystemInfoLoaded(query_nix_system_info(count)),
                                );
                            }
                        }
                        WorkerCmd::RunOnce(attr) => match run_nix_once(&attr, &evt_tx) {
                            Ok(()) => {
                                send_evt(
                                    &evt_tx,
                                    &wake_tx,
                                    WorkerEvent::TaskFinished {
                                        ok: true,
                                        message: vexel_i18n::tf(
                                            "store.status.run_started",
                                            &[("pkg", &attr)],
                                        ),
                                    },
                                );
                            }
                            Err(err) => {
                                send_evt(
                                    &evt_tx,
                                    &wake_tx,
                                    WorkerEvent::TaskFinished {
                                        ok: false,
                                        message: vexel_i18n::tf(
                                            "store.status.action_err",
                                            &[("error", &err)],
                                        ),
                                    },
                                );
                            }
                        },
                        WorkerCmd::UpgradeAll => {
                            let res = run_nix_profile_upgrade_all(&evt_tx);
                            let list = query_profile_list();
                            let count = list.len();
                            send_evt(&evt_tx, &wake_tx, WorkerEvent::installed(list));
                            match res {
                                Ok(()) => {
                                    crate::updates::clear_cached_updates(false, true);
                                    notify_shell_apps_changed();
                                    send_evt(
                                        &evt_tx,
                                        &wake_tx,
                                        WorkerEvent::TaskFinished {
                                            ok: true,
                                            message: vexel_i18n::t("store.status.upgrade_ok"),
                                        },
                                    );
                                }
                                Err(err) => {
                                    send_evt(
                                        &evt_tx,
                                        &wake_tx,
                                        WorkerEvent::TaskFinished {
                                            ok: false,
                                            message: vexel_i18n::tf(
                                                "store.status.action_err",
                                                &[("error", &err)],
                                            ),
                                        },
                                    );
                                }
                            }
                            send_evt(
                                &evt_tx,
                                &wake_tx,
                                WorkerEvent::SystemInfoLoaded(query_nix_system_info(count)),
                            );
                        }
                        WorkerCmd::GarbageCollect => {
                            let sys_before = query_nix_system_info(0);
                            let res = run_garbage_collect(&sys_before, &evt_tx);
                            let list = query_profile_list();
                            send_evt(
                                &evt_tx,
                                &wake_tx,
                                WorkerEvent::SystemInfoLoaded(query_nix_system_info(list.len())),
                            );
                            match res {
                                Ok(()) => {
                                    send_evt(
                                        &evt_tx,
                                        &wake_tx,
                                        WorkerEvent::TaskFinished {
                                            ok: true,
                                            message: vexel_i18n::t("store.status.gc_ok"),
                                        },
                                    );
                                }
                                Err(err) => {
                                    send_evt(
                                        &evt_tx,
                                        &wake_tx,
                                        WorkerEvent::TaskFinished {
                                            ok: false,
                                            message: vexel_i18n::tf(
                                                "store.status.action_err",
                                                &[("error", &err)],
                                            ),
                                        },
                                    );
                                }
                            }
                        }
                        WorkerCmd::SystemUpdate { boot_only } => {
                            let sys_before = query_nix_system_info(0);
                            let res = run_nixos_system_update(&sys_before, boot_only, &evt_tx);
                            let list = query_profile_list();
                            send_evt(&evt_tx, &wake_tx, WorkerEvent::installed(list.clone()));
                            match res {
                                Ok(()) => {
                                    crate::updates::clear_cached_updates(true, false);
                                    notify_shell_apps_changed();
                                    let msg = if boot_only {
                                        vexel_i18n::t("store.status.sys_update_boot_ok")
                                    } else {
                                        vexel_i18n::t("store.status.sys_update_switch_ok")
                                    };
                                    send_evt(
                                        &evt_tx,
                                        &wake_tx,
                                        WorkerEvent::TaskFinished {
                                            ok: true,
                                            message: msg,
                                        },
                                    );
                                }
                                Err(err) => {
                                    send_evt(
                                        &evt_tx,
                                        &wake_tx,
                                        WorkerEvent::TaskFinished {
                                            ok: false,
                                            message: vexel_i18n::tf(
                                                "store.status.action_err",
                                                &[("error", &err)],
                                            ),
                                        },
                                    );
                                }
                            }
                            send_evt(
                                &evt_tx,
                                &wake_tx,
                                WorkerEvent::SystemInfoLoaded(query_nix_system_info(list.len())),
                            );
                        }
                        WorkerCmd::SystemRollback => {
                            let sys_before = query_nix_system_info(0);
                            let res = run_nixos_system_rollback(&sys_before, &evt_tx);
                            let list = query_profile_list();
                            send_evt(&evt_tx, &wake_tx, WorkerEvent::installed(list.clone()));
                            match res {
                                Ok(()) => {
                                    notify_shell_apps_changed();
                                    send_evt(
                                        &evt_tx,
                                        &wake_tx,
                                        WorkerEvent::TaskFinished {
                                            ok: true,
                                            message: vexel_i18n::t("store.status.sys_rollback_ok"),
                                        },
                                    );
                                }
                                Err(err) => {
                                    send_evt(
                                        &evt_tx,
                                        &wake_tx,
                                        WorkerEvent::TaskFinished {
                                            ok: false,
                                            message: vexel_i18n::tf(
                                                "store.status.action_err",
                                                &[("error", &err)],
                                            ),
                                        },
                                    );
                                }
                            }
                            send_evt(
                                &evt_tx,
                                &wake_tx,
                                WorkerEvent::SystemInfoLoaded(query_nix_system_info(list.len())),
                            );
                        }
                        WorkerCmd::CheckFirmware => {
                            send_evt(
                                &evt_tx,
                                &wake_tx,
                                WorkerEvent::FirmwareChecked(
                                    crate::firmware::check_firmware_updates(),
                                ),
                            );
                        }
                        WorkerCmd::RefreshFirmware => {
                            let res = crate::firmware::refresh_metadata(&evt_tx);
                            let status = crate::firmware::check_firmware_updates();
                            let (ok, message) = status.refresh_result(res);
                            send_evt(&evt_tx, &wake_tx, WorkerEvent::FirmwareChecked(status));
                            send_evt(&evt_tx, &wake_tx, WorkerEvent::TaskFinished { ok, message });
                        }
                        WorkerCmd::InstallFirmware {
                            device_id,
                            name,
                            needs_reboot,
                        } => {
                            let res = crate::firmware::install_update(&device_id, &evt_tx);
                            send_evt(
                                &evt_tx,
                                &wake_tx,
                                WorkerEvent::FirmwareChecked(
                                    crate::firmware::check_firmware_updates(),
                                ),
                            );
                            let (ok, message) = match res {
                                Ok(()) if needs_reboot => (
                                    true,
                                    vexel_i18n::tf(
                                        "store.fw.install_ok_reboot",
                                        &[("device", &name)],
                                    ),
                                ),
                                Ok(()) => (
                                    true,
                                    vexel_i18n::tf("store.fw.install_ok", &[("device", &name)]),
                                ),
                                Err(err) => {
                                    (false, vexel_i18n::tf("store.fw.error", &[("error", &err)]))
                                }
                            };
                            send_evt(&evt_tx, &wake_tx, WorkerEvent::TaskFinished { ok, message });
                        }
                    }
                }
            });

        Self {
            cmd_tx,
            evt_rx,
            wake_rx,
            changes: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Whether a requested change is still running or waiting to run.
    pub fn is_changing(&self) -> bool {
        self.changes.load(Ordering::SeqCst) > 0
    }

    /// Keeps reading what the running programs write until every requested change is done.
    /// Returns whether the last one worked and its message.
    pub fn wait_for_changes(&self) -> Option<(bool, String)> {
        let mut result = None;
        loop {
            let running = self.is_changing();
            for ev in self.drain_events() {
                if let WorkerEvent::TaskFinished { ok, message } = ev {
                    if !message.is_empty() {
                        result = Some((ok, message));
                    }
                }
            }
            if !running {
                return result;
            }
            thread::sleep(Duration::from_millis(150));
        }
    }

    pub fn wake_fd(&self) -> Option<RawFd> {
        self.wake_rx.as_ref().map(AsRawFd::as_raw_fd)
    }

    /// The initial profile and firmware probes may still be running when the
    /// user confirms an action. Do not let a second confirmation queue it again.
    pub fn enqueue(&self, cmd: WorkerCmd, busy: &mut Option<String>) -> Result<bool, String> {
        let label = cmd.task_label();
        if busy.is_some() && label.is_some() {
            return Ok(false);
        }
        let change = cmd
            .changes_something()
            .then(|| ChangeInProgress::new(&self.changes));
        self.cmd_tx
            .send((cmd, change))
            .map_err(|_| vexel_i18n::t("store.err.worker"))?;
        if label.is_some() {
            *busy = label;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn drain_events(&self) -> Vec<WorkerEvent> {
        if let Some(mut s) = self.wake_rx.as_ref().and_then(|r| r.try_clone().ok()) {
            let mut buf = [0u8; 64];
            while matches!(s.read(&mut buf), Ok(n) if n > 0) {}
        }
        let mut out = Vec::new();
        while let Ok(ev) = self.evt_rx.try_recv() {
            out.push(ev);
        }
        out
    }
}

/// Directories that hold the system's and the user's programs on NixOS, searched after
/// `PATH`. systemd units (the update-check timer) run with a `PATH` of coreutils and little
/// else, so `nix`, `git` and `curl` are only found through these.
fn fallback_bin_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("/run/current-system/sw/bin")];
    if let Some(user) = std::env::var_os("USER").filter(|u| !u.is_empty()) {
        dirs.push(Path::new("/etc/profiles/per-user").join(user).join("bin"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        dirs.push(Path::new(&home).join(".nix-profile/bin"));
    }
    dirs.push(PathBuf::from("/nix/var/nix/profiles/default/bin"));
    dirs
}

fn find_in_dirs(name: &str, dirs: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    dirs.into_iter()
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// Absolute path of a program: from `PATH`, else from the NixOS system and user profiles.
pub(crate) fn find_tool(name: &str) -> Option<PathBuf> {
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    find_in_dirs(name, path_dirs.into_iter().chain(fallback_bin_dirs()))
}

/// A command for `name`, resolved with [`find_tool`]; falls back to the bare name so the
/// spawn error names the missing program.
pub(crate) fn tool_command(name: &str) -> Command {
    Command::new(find_tool(name).unwrap_or_else(|| PathBuf::from(name)))
}

pub fn find_nix_binary() -> Option<String> {
    find_tool("nix").map(|p| p.to_string_lossy().into_owned())
}

fn registry_json_defines_nixpkgs(raw: &str) -> bool {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    let Some(flakes) = val.get("flakes").and_then(Value::as_array) else {
        return false;
    };
    flakes.iter().any(|entry| {
        let is_nixpkgs = entry
            .get("from")
            .and_then(|f| f.get("id"))
            .and_then(Value::as_str)
            == Some("nixpkgs");
        if !is_nixpkgs {
            return false;
        }
        let Some(to) = entry.get("to") else {
            return false;
        };
        if to.get("type").and_then(Value::as_str) == Some("path") {
            return to
                .get("path")
                .and_then(Value::as_str)
                .is_some_and(|p| Path::new(p).exists());
        }
        true
    })
}

fn registry_file_defines_nixpkgs(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .is_some_and(|raw| registry_json_defines_nixpkgs(&raw))
}

fn has_local_nixpkgs_registry() -> bool {
    if registry_file_defines_nixpkgs(Path::new("/etc/nix/registry.json")) {
        return true;
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty()
            && registry_file_defines_nixpkgs(&Path::new(&xdg).join("nix/registry.json"))
        {
            return true;
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty()
            && registry_file_defines_nixpkgs(&Path::new(&home).join(".config/nix/registry.json"))
        {
            return true;
        }
    }
    false
}

fn nix_base_cmd() -> Result<Command, String> {
    let bin = find_nix_binary().ok_or_else(|| vexel_i18n::t("store.err.no_nix"))?;
    let mut cmd = Command::new(bin);
    cmd.args(["--extra-experimental-features", "nix-command flakes"]);
    Ok(cmd)
}

/// Builds a `nix` command for `nixpkgs` flake refs.
/// When a local system/user registry already maps `nixpkgs` (standard on NixOS),
/// disables the remote global `flake-registry.json` fetch so offline sessions and
/// stale fetcher caches cannot fail with a missing store `flake-registry.json`.
pub(crate) fn nix_nixpkgs_cmd() -> Result<Command, String> {
    let mut cmd = nix_base_cmd()?;
    if has_local_nixpkgs_registry() {
        cmd.args(["--option", "flake-registry", ""]);
    }
    Ok(cmd)
}

fn is_missing_store_path_err(err: &str) -> bool {
    err.contains("store path") && err.contains("does not exist")
}

fn is_unknown_subcommand_err(err: &str) -> bool {
    err.contains("not a recognised flag")
        || err.contains("is not a valid")
        || err.contains("unknown")
}

fn is_repair_privilege_err(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("not a trusted user")
        || low.contains("not privileged to repair")
        || low.contains("cannot repair")
        || low.contains("operation not permitted")
}

/// The lines of a program's output. Bytes that are no UTF-8 are replaced: giving up on them
/// would close the pipe, and with it end the program at its next output.
fn lossy_lines(out: impl Read) -> impl Iterator<Item = String> {
    BufReader::new(out)
        .split(b'\n')
        .map_while(Result::ok)
        .map(|line| String::from_utf8_lossy(&line).into_owned())
}

pub(crate) fn run_cmd_streaming_both(
    mut cmd: Command,
    evt_tx: &Sender<WorkerEvent>,
) -> Result<(), String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let mut last_line = String::new();
    let mut last_error_line = String::new();

    let stdout_handle = child.stdout.take().map(|stdout| {
        let tx = evt_tx.clone();
        thread::spawn(move || {
            let mut last = String::new();
            for line in lossy_lines(stdout) {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    last = trimmed.to_string();
                    let _ = tx.send(WorkerEvent::TaskLog(trimmed.to_string()));
                }
            }
            last
        })
    });

    if let Some(stderr) = child.stderr.take() {
        for line in lossy_lines(stderr) {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                if trimmed.starts_with("error:") || trimmed.starts_with("Error:") {
                    last_error_line = trimmed.to_string();
                }
                last_line = trimmed.to_string();
                let _ = evt_tx.send(WorkerEvent::TaskLog(trimmed.to_string()));
            }
        }
    }

    let stdout_last = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    if last_line.is_empty() {
        last_line = stdout_last;
    }

    let status = child.wait().map_err(|e| e.to_string())?;
    let best_err = if !last_error_line.is_empty() {
        last_error_line
    } else {
        last_line
    };
    if status.success() {
        Ok(())
    } else if status.code() == Some(126) || status.code() == Some(127) {
        Err(if best_err.is_empty() {
            vexel_i18n::t("store.err.auth_cancelled")
        } else {
            best_err
        })
    } else if !best_err.is_empty() {
        Err(best_err)
    } else {
        Err(format!("exit code {:?}", status.code()))
    }
}

fn run_nix_cmd_streaming(
    mut cmd: Command,
    args: &[&str],
    evt_tx: &Sender<WorkerEvent>,
) -> Result<(), String> {
    cmd.args(args);
    run_cmd_streaming_both(cmd, evt_tx)
}

fn privileged_sh_cmd(script: &str, args: &[&str]) -> Result<Command, String> {
    let mut cmd = vexel_protocol::privilege::privileged_command("sh")
        .ok_or_else(|| vexel_i18n::t("store.err.no_pkexec"))?;
    cmd.arg("-c").arg(script).arg("vexel-nixos-ops");
    for a in args {
        cmd.arg(a);
    }
    Ok(cmd)
}

fn is_dir_writable_by_user(dir: &Path) -> bool {
    let probe = dir.join(format!(".vexel-write-probe.{}", std::process::id()));
    if fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok()
    {
        let _ = fs::remove_file(&probe);
        true
    } else {
        false
    }
}

/// Root side of a flake system update: `$1` the flake to build, `$2` `switch` or `boot`,
/// `$3` the folder of the flake, `$4` `1` to update its inputs first.
///
/// `flake.lock` goes back to what it was unless a new system was built: the update check
/// compares that file with the upstream, so a renewed one would report a system as current
/// that still runs the old packages.
const FLAKE_UPDATE_SCRIPT: &str = r#"set -eu
export PATH="/run/wrappers/bin:/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:${PATH:-/usr/bin:/bin}"
FLAKE_REF="$1"
MODE="$2"
FLAKE_DIR="$3"
UPDATE="$4"
PROFILE=/nix/var/nix/profiles/system
OLD_SYS=$(readlink -f "$PROFILE" 2>/dev/null || true)
if [ "$UPDATE" = 1 ]; then
  LOCK=$(readlink -f "$FLAKE_DIR/flake.lock")
  BACKUP=""
  if [ -e "$LOCK" ]; then
    BACKUP=$(mktemp "$(dirname "$LOCK")/.flake.lock.bak.XXXXXX")
    cp -p "$LOCK" "$BACKUP"
  fi
  finish() {
    status=$?
    trap - EXIT
    if [ "$status" != 0 ] && [ "$(readlink -f "$PROFILE" 2>/dev/null || true)" = "$OLD_SYS" ]; then
      if [ -n "$BACKUP" ]; then mv -f "$BACKUP" "$LOCK"; else rm -f "$LOCK"; fi
      echo "==> no new system was built; flake.lock was put back." || true
    elif [ -n "$BACKUP" ]; then
      rm -f "$BACKUP"
    fi
    exit "$status"
  }
  trap finish EXIT
  # The Store that reads the output may be gone; without this the shell would just end.
  trap 'exit 1' HUP INT PIPE TERM
  echo "==> nix flake update ($FLAKE_DIR)"
  (cd "$FLAKE_DIR" && nix --extra-experimental-features 'nix-command flakes' flake update)
fi
echo "==> nixos-rebuild $MODE --flake $FLAKE_REF"
nixos-rebuild "$MODE" --flake "$FLAKE_REF"
NEW_SYS=$(readlink -f "$PROFILE" 2>/dev/null || true)
if [ -n "$OLD_SYS" ] && [ -n "$NEW_SYS" ] && [ "$OLD_SYS" != "$NEW_SYS" ]; then
  echo "==> Package diff (nix store diff-closures):"
  nix --extra-experimental-features 'nix-command flakes' store diff-closures "$OLD_SYS" "$NEW_SYS" || true
elif [ -n "$OLD_SYS" ] && [ "$OLD_SYS" = "$NEW_SYS" ]; then
  echo "==> System is already up to date (no package changes)."
fi"#;

/// The same for a flake the user may write: `update` renews its `flake.lock`, `rebuild` asks
/// for the password and builds. When the rebuild fails or is cancelled and `profile` still
/// is the old system, `flake.lock` gets its old content back, unless someone else changed it.
fn update_flake_then_rebuild(
    flake_dir: &Path,
    profile: &Path,
    update: impl FnOnce() -> Result<(), String>,
    rebuild: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let lock = flake_dir.join("flake.lock");
    // Through a link, so that it stays one.
    let lock = fs::canonicalize(&lock).unwrap_or(lock);
    let system = fs::canonicalize(profile).ok();
    let before = fs::read(&lock).ok();
    // Made now and renamed later: a full disk is a common reason for a failed rebuild, and
    // writing the old content then could leave an empty file.
    let backup = lock.with_file_name(format!(".flake.lock.bak.{}", std::process::id()));
    if before.is_some() {
        fs::copy(&lock, &backup).map_err(|e| format!("{}: {e}", backup.display()))?;
    }
    if let Err(e) = update() {
        let _ = fs::remove_file(&backup);
        return Err(e);
    }
    let updated = fs::read(&lock).ok();
    let result = rebuild();
    if result.is_err()
        && updated != before
        && fs::canonicalize(profile).ok() == system
        && fs::read(&lock).ok() == updated
    {
        let restored = match &before {
            Some(_) => fs::rename(&backup, &lock),
            None => fs::remove_file(&lock),
        };
        if let Err(e) = restored {
            tracing::warn!("could not put {} back: {e}", lock.display());
        }
    }
    let _ = fs::remove_file(&backup);
    result
}

fn run_nixos_system_update(
    info: &NixSystemInfo,
    boot_only: bool,
    evt_tx: &Sender<WorkerEvent>,
) -> Result<(), String> {
    if !info.is_nixos {
        return Err(vexel_i18n::t("store.err.not_nixos"));
    }
    match info.config_mode {
        NixOsConfigMode::LiveIso => Err(vexel_i18n::t("store.err.live_iso")),
        NixOsConfigMode::NotNixOs | NixOsConfigMode::Unconfigured => {
            Err(vexel_i18n::t("store.err.no_nixos_config"))
        }
        NixOsConfigMode::Flake => {
            let flake_dir = info.flake_dir.as_str();
            let mode = if boot_only { "boot" } else { "switch" };
            let user_writable = is_dir_writable_by_user(Path::new(flake_dir));
            // The configuration is named after the hostname of the installation, which
            // nixos-rebuild would look up under the current one.
            let flake_ref = vexel_protocol::system_flake_ref(flake_dir);
            // An own flake is updated as the user, so the file keeps its owner.
            let update_as_root = if user_writable { "0" } else { "1" };
            let rebuild = privileged_sh_cmd(
                FLAKE_UPDATE_SCRIPT,
                &[&flake_ref, mode, flake_dir, update_as_root],
            )?;
            if !user_writable {
                return run_cmd_streaming_both(rebuild, evt_tx);
            }
            let _ = evt_tx.send(WorkerEvent::TaskLog(format!(
                "==> nix flake update ({flake_dir})"
            )));
            let mut update = nix_base_cmd()?;
            update.current_dir(flake_dir).args(["flake", "update"]);
            update_flake_then_rebuild(
                Path::new(flake_dir),
                Path::new("/nix/var/nix/profiles/system"),
                || run_cmd_streaming_both(update, evt_tx),
                || run_cmd_streaming_both(rebuild, evt_tx),
            )
        }
        NixOsConfigMode::Channels => {
            let mode = if boot_only { "boot" } else { "switch" };
            let script = r#"set -eu
export PATH="/run/wrappers/bin:/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:${PATH:-/usr/bin:/bin}"
MODE="$1"
OLD_SYS=$(readlink -f /nix/var/nix/profiles/system 2>/dev/null || true)
echo "==> nix-channel --update"
nix-channel --update
echo "==> nixos-rebuild $MODE"
nixos-rebuild "$MODE"
NEW_SYS=$(readlink -f /nix/var/nix/profiles/system 2>/dev/null || true)
if [ -n "$OLD_SYS" ] && [ -n "$NEW_SYS" ] && [ "$OLD_SYS" != "$NEW_SYS" ]; then
  echo "==> Package diff (nix store diff-closures):"
  nix --extra-experimental-features 'nix-command flakes' store diff-closures "$OLD_SYS" "$NEW_SYS" || true
elif [ -n "$OLD_SYS" ] && [ "$OLD_SYS" = "$NEW_SYS" ]; then
  echo "==> System is already up to date (no package changes)."
fi"#;
            let cmd = privileged_sh_cmd(script, &[mode])?;
            run_cmd_streaming_both(cmd, evt_tx)
        }
    }
}

fn run_nixos_system_rollback(
    info: &NixSystemInfo,
    evt_tx: &Sender<WorkerEvent>,
) -> Result<(), String> {
    if !info.is_nixos {
        return Err(vexel_i18n::t("store.err.not_nixos"));
    }
    if info.config_mode == NixOsConfigMode::LiveIso {
        return Err(vexel_i18n::t("store.err.live_iso"));
    }
    if !info.can_rollback {
        return Err(vexel_i18n::t("store.err.no_rollback_gen"));
    }
    let script = r#"set -eu
export PATH="/run/wrappers/bin:/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:${PATH:-/usr/bin:/bin}"
OLD_SYS=$(readlink -f /nix/var/nix/profiles/system 2>/dev/null || true)
echo "==> nixos-rebuild switch --rollback"
nixos-rebuild switch --rollback
NEW_SYS=$(readlink -f /nix/var/nix/profiles/system 2>/dev/null || true)
if [ -n "$OLD_SYS" ] && [ -n "$NEW_SYS" ] && [ "$OLD_SYS" != "$NEW_SYS" ]; then
  echo "==> Package diff (nix store diff-closures):"
  nix --extra-experimental-features 'nix-command flakes' store diff-closures "$OLD_SYS" "$NEW_SYS" || true
fi"#;
    let cmd = privileged_sh_cmd(script, &[])?;
    run_cmd_streaming_both(cmd, evt_tx)
}

fn run_garbage_collect(info: &NixSystemInfo, evt_tx: &Sender<WorkerEvent>) -> Result<(), String> {
    if info.config_mode.can_update_system() {
        let script = r#"set -eu
export PATH="/run/wrappers/bin:/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:${PATH:-/usr/bin:/bin}"
echo "==> nix-collect-garbage --delete-older-than 14d"
nix-collect-garbage --delete-older-than 14d
echo "==> nix store gc"
nix --extra-experimental-features 'nix-command flakes' store gc"#;
        let cmd = privileged_sh_cmd(script, &[])?;
        run_cmd_streaming_both(cmd, evt_tx)
    } else {
        run_nix_streaming(&["store", "gc"], evt_tx)
    }
}

fn run_nix_streaming(args: &[&str], evt_tx: &Sender<WorkerEvent>) -> Result<(), String> {
    run_nix_cmd_streaming(nix_base_cmd()?, args, evt_tx)
}

/// Runs a `nixpkgs` flake command and automatically recovers from stale Nix DB / eval-cache
/// entries (e.g. `error: store path '/nix/store/...-source.drv' does not exist`) by retrying
/// with `--option eval-cache false` and `--repair` so Nix rewrites missing `.drv`/store files.
fn run_nix_nixpkgs_with_repair(
    args: &[&str],
    allow_unfree: bool,
    evt_tx: &Sender<WorkerEvent>,
) -> Result<(), String> {
    let mut base_cmd = nix_nixpkgs_cmd()?;
    if allow_unfree {
        base_cmd.env("NIXPKGS_ALLOW_UNFREE", "1");
    }
    match run_nix_cmd_streaming(base_cmd, args, evt_tx) {
        Ok(()) => Ok(()),
        Err(err) if is_missing_store_path_err(&err) => {
            let _ = evt_tx.send(WorkerEvent::TaskLog(
                "Missing store path detected in Nix DB/cache — retrying with --repair (bypassing eval cache)..."
                    .to_string(),
            ));
            let mut repair_cmd = nix_nixpkgs_cmd()?;
            if allow_unfree {
                repair_cmd.env("NIXPKGS_ALLOW_UNFREE", "1");
            }
            repair_cmd.args(["--option", "eval-cache", "false"]);
            let mut repair_args: Vec<&str> = args.to_vec();
            repair_args.push("--repair");
            match run_nix_cmd_streaming(repair_cmd, &repair_args, evt_tx) {
                Ok(()) => Ok(()),
                Err(repair_err) if is_repair_privilege_err(&repair_err) => {
                    let _ = evt_tx.send(WorkerEvent::TaskLog(
                        "Nix --repair requires trusted-user privileges — retrying with --refresh..."
                            .to_string(),
                    ));
                    let mut fallback_cmd = nix_nixpkgs_cmd()?;
                    if allow_unfree {
                        fallback_cmd.env("NIXPKGS_ALLOW_UNFREE", "1");
                    }
                    fallback_cmd.args(["--option", "eval-cache", "false"]);
                    let mut fallback_args: Vec<&str> = args.to_vec();
                    fallback_args.push("--refresh");
                    run_nix_cmd_streaming(fallback_cmd, &fallback_args, evt_tx)
                }
                Err(repair_err) => Err(repair_err),
            }
        }
        Err(err) => Err(err),
    }
}

fn is_known_unfree_attr(attr: &str) -> bool {
    matches!(
        attr.to_ascii_lowercase().as_str(),
        "vscode"
            | "spotify"
            | "obsidian"
            | "discord"
            | "steam"
            | "slack"
            | "zoom-us"
            | "google-chrome"
            | "brave"
            | "1password-gui"
    )
}

/// What went wrong although the new system is in place, for the end of a status message.
type SwitchTrouble = String;

/// Runs [`MANAGED_APPLY_SCRIPT`](vexel_protocol::MANAGED_APPLY_SCRIPT) in `cmd`.
fn run_managed_apply(
    cmd: Command,
    evt_tx: &Sender<WorkerEvent>,
) -> Result<Option<SwitchTrouble>, String> {
    let (tx, rx) = mpsc::channel();
    let forward = evt_tx.clone();
    let log = thread::spawn(move || {
        let mut log = String::new();
        for ev in rx {
            if let WorkerEvent::TaskLog(line) = &ev {
                log.push_str(line);
                log.push('\n');
            }
            let _ = forward.send(ev);
        }
        log
    });
    let res = run_cmd_streaming_both(cmd, &tx);
    drop(tx);
    let log = log.join().unwrap_or_default();
    res?;
    Ok(
        vexel_protocol::switched_with_errors(&log).map(|units| match units {
            Some(units) => vexel_i18n::tf("store.status.units_failed", &[("units", &units)]),
            None => vexel_i18n::t("store.status.switch_errors"),
        }),
    )
}

/// The end of a change that worked. With `trouble` it is shown until it is dismissed.
fn finished_change(done: String, trouble: Option<SwitchTrouble>) -> WorkerEvent {
    match trouble {
        Some(trouble) => WorkerEvent::TaskFinished {
            ok: false,
            message: format!("{done}, {trouble}"),
        },
        None => WorkerEvent::TaskFinished {
            ok: true,
            message: done,
        },
    }
}

/// Re-read the live `vexel-managed.nix`, apply `edit` to it and install it with a rebuild.
/// Reading at apply time keeps concurrent changes from VEXEL Settings intact; the root
/// script refuses to write if the file changed between this read and the write.
fn update_managed_nix_streaming(
    edit: impl FnOnce(&mut vexel_protocol::VexelManagedConfig) -> Result<(), String>,
    evt_tx: &Sender<WorkerEvent>,
) -> Result<Option<SwitchTrouble>, String> {
    let (current_raw, mut cfg) = vexel_protocol::read_managed_nix_for_edit()?;
    edit(&mut cfg)?;
    let staged = vexel_protocol::StagedManagedApply::new(&cfg, current_raw.as_deref())?;
    let args = staged.script_args(true);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match privileged_sh_cmd(vexel_protocol::MANAGED_APPLY_SCRIPT, &arg_refs) {
        Ok(cmd) => run_managed_apply(cmd, evt_tx),
        Err(e) => Err(e),
    }
}

fn run_nix_profile_add(
    attr: &str,
    target: InstallTarget,
    evt_tx: &Sender<WorkerEvent>,
) -> Result<Option<SwitchTrouble>, String> {
    // The target named by the button is the only one the user selected.
    target.check(InstallTarget::current())?;
    if target == InstallTarget::ManagedSystem {
        let _ = evt_tx.send(WorkerEvent::TaskLog(format!(
            "Declarative VEXEL OS mode: adding '{attr}' to /etc/nixos/vexel-managed.nix…"
        )));
        return update_managed_nix_streaming(
            |cfg| {
                cfg.add_package(attr)?;
                if is_known_unfree_attr(attr) {
                    cfg.allow_unfree = Some(true);
                }
                Ok(())
            },
            evt_tx,
        );
    }
    let flake_ref = format!("nixpkgs#{attr}");
    let allow_unfree = is_known_unfree_attr(attr);
    let add_args: Vec<&str> = if allow_unfree {
        vec!["profile", "add", "--impure", &flake_ref]
    } else {
        vec!["profile", "add", &flake_ref]
    };
    let install_args: Vec<&str> = if allow_unfree {
        vec!["profile", "install", "--impure", &flake_ref]
    } else {
        vec!["profile", "install", &flake_ref]
    };
    match run_nix_nixpkgs_with_repair(&add_args, allow_unfree, evt_tx) {
        Err(err) if is_unknown_subcommand_err(&err) => {
            run_nix_nixpkgs_with_repair(&install_args, allow_unfree, evt_tx)
        }
        res => res,
    }
    .map(|()| None)
}

/// Removes a package from the user's Nix profile (or declaratively from `/etc/nixos/vexel-managed.nix` on VEXEL OS).
fn run_nix_profile_remove(
    package: &InstalledProfilePkg,
    evt_tx: &Sender<WorkerEvent>,
) -> (
    Result<Option<SwitchTrouble>, String>,
    Option<Vec<InstalledProfilePkg>>,
) {
    // The same package can be installed both system-wide and in the user profile.
    // Only the explicit managed row authorizes a system rebuild.
    if package.managed() {
        let attr = &package.attr;
        let _ = evt_tx.send(WorkerEvent::TaskLog(format!(
            "Declarative VEXEL OS mode: removing '{attr}' from /etc/nixos/vexel-managed.nix…"
        )));
        let res = update_managed_nix_streaming(
            |cfg| {
                cfg.remove_package(attr)
                    .then_some(())
                    .ok_or_else(|| vexel_i18n::t("store.err.profile_changed"))
            },
            evt_tx,
        );
        let list = checked_profile_list().ok();
        return (res, list);
    }
    let (res, list) = remove_profile_entry(package, checked_profile_list, |key| {
        run_nix_streaming(&["profile", "remove", "--", key], evt_tx)
    });
    (res.map(|()| None), list)
}

/// Re-check the exact entry after confirmation. A legacy index or modern
/// element name can have been reused. Never retry by attribute: that can
/// remove a second, unrelated entry from another flake.
fn remove_profile_entry(
    package: &InstalledProfilePkg,
    mut query: impl FnMut() -> Result<Vec<InstalledProfilePkg>, String>,
    remove: impl FnOnce(&str) -> Result<(), String>,
) -> (Result<(), String>, Option<Vec<InstalledProfilePkg>>) {
    let before = match query() {
        Ok(list) => list,
        Err(e) => return (Err(e), None),
    };
    if !before.contains(package) {
        return (
            Err(vexel_i18n::t("store.err.profile_changed")),
            Some(before),
        );
    }
    let result = remove(&package.element_key);
    // An unreadable profile is not evidence that the entry disappeared.
    let after = match query() {
        Ok(list) => list,
        Err(e) => return (result.and(Err(e)), None),
    };
    if result.is_ok() && after.contains(package) {
        return (Err(vexel_i18n::t("store.err.remove_failed")), Some(after));
    }
    (result, Some(after))
}

fn is_unfree_err(err: &str) -> bool {
    err.contains("unfree license")
}

fn run_nix_profile_upgrade_all(evt_tx: &Sender<WorkerEvent>) -> Result<(), String> {
    let allow_unfree = query_profile_list()
        .iter()
        .any(|p| is_known_unfree_attr(&p.attr));
    with_unfree_if_needed(allow_unfree, |allow| upgrade_profile(allow, evt_tx))
}

/// One unfree package in the profile makes Nix refuse the whole upgrade. Whoever installed it
/// has agreed to it, so when `run` fails for that reason it gets a second try that allows it.
fn with_unfree_if_needed(
    allow_unfree: bool,
    mut run: impl FnMut(bool) -> Result<(), String>,
) -> Result<(), String> {
    match run(allow_unfree) {
        Err(err) if !allow_unfree && is_unfree_err(&err) => run(true),
        other => other,
    }
}

fn upgrade_profile(allow_unfree: bool, evt_tx: &Sender<WorkerEvent>) -> Result<(), String> {
    let mut args = vec!["profile", "upgrade", "--all"];
    let mut cmd = nix_base_cmd()?;
    if allow_unfree {
        args.push("--impure");
        cmd.env("NIXPKGS_ALLOW_UNFREE", "1");
    }
    match run_nix_cmd_streaming(cmd, &args, evt_tx) {
        Err(err)
            if is_missing_store_path_err(&err)
                || (err.contains("flake-registry.json") && has_local_nixpkgs_registry()) =>
        {
            run_nix_nixpkgs_with_repair(&args, allow_unfree, evt_tx)
        }
        other => other,
    }
}

/// Whether a package brings a program with a window, going by its desktop entries in `outs`.
/// One without any (ripgrep) or with `Terminal=true` (btop) needs a terminal.
fn has_window(outs: &[PathBuf]) -> bool {
    outs.iter()
        .filter_map(|out| fs::read_dir(out.join("share/applications")).ok())
        .flat_map(|dir| dir.flatten())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "desktop"))
        .filter_map(|path| vexel_protocol::sys::files::read_desktop_entry(&path).ok())
        .any(|entry| {
            !entry
                .lines()
                .any(|l| l.replace(' ', "").eq_ignore_ascii_case("Terminal=true"))
        })
}

/// Runs its arguments after the first, and keeps the terminal open so that the output of a
/// program that ends right away can be read. The first argument is what to say then.
const RUN_AND_WAIT_SCRIPT: &str =
    r#"hint="$1"; shift; "$@"; printf '\n%s ' "$hint"; read -r _ || true"#;

/// `cmd` wrapped so that it runs in a terminal window.
fn in_terminal(cmd: &Command) -> Command {
    let sibling = std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("vexel-term"))
        .filter(|p| p.is_file());
    let mut term = match sibling {
        Some(path) => Command::new(path),
        None => tool_command("vexel-term"),
    };
    term.args(["-e", "sh", "-c", RUN_AND_WAIT_SCRIPT, "sh"])
        .arg(vexel_i18n::t("store.status.run_press_enter"))
        .arg(cmd.get_program())
        .args(cmd.get_args());
    for (key, value) in cmd.get_envs() {
        if let Some(value) = value {
            term.env(key, value);
        }
    }
    term
}

/// Starts `cmd` on its own. Fails when it cannot be started or gives up within `patience`.
fn start_detached(mut cmd: Command, patience: Duration) -> Result<(), String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{}: {e}", cmd.get_program().to_string_lossy()))?;
    let deadline = std::time::Instant::now() + patience;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(vexel_i18n::tf(
                    "store.err.run_failed",
                    &[("status", &status.to_string())],
                ));
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(50));
            }
            _ => break,
        }
    }
    // Collects the exit status once the program ends, or it would stay as a zombie.
    thread::spawn(move || child.wait());
    Ok(())
}

/// Tries a package without installing it. It is fetched first, so that a package that does
/// not exist, is not available for this machine or is refused is reported with its reason.
fn run_nix_once(attr: &str, evt_tx: &Sender<WorkerEvent>) -> Result<(), String> {
    let flake_ref = format!("nixpkgs#{attr}");
    let allow_unfree = is_known_unfree_attr(attr);
    let with_flags = |args: &[&str]| -> Vec<String> {
        let mut args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        if allow_unfree {
            args.push("--impure".into());
        }
        args.push(flake_ref.clone());
        args
    };
    let nix = |args: &[&str]| -> Result<Command, String> {
        let mut cmd = nix_nixpkgs_cmd()?;
        if allow_unfree {
            cmd.env("NIXPKGS_ALLOW_UNFREE", "1");
        }
        cmd.args(with_flags(args));
        Ok(cmd)
    };

    let build = with_flags(&["build", "--no-link"]);
    let build: Vec<&str> = build.iter().map(String::as_str).collect();
    run_nix_nixpkgs_with_repair(&build, allow_unfree, evt_tx)?;
    let outs: Vec<PathBuf> = nix(&["build", "--no-link", "--print-out-paths"])?
        .stdin(Stdio::null())
        .output()
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default();

    let run = nix(&["run"])?;
    let run = if has_window(&outs) {
        run
    } else {
        in_terminal(&run)
    };
    start_detached(run, Duration::from_secs(3))
}

/// Normalizes a Nixpkgs search key such as `legacyPackages.x86_64-linux.ripgrep` -> `ripgrep`.
pub fn normalize_nixpkgs_attr(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("legacyPackages.") {
        if let Some((_, attr)) = rest.split_once('.') {
            return attr.to_string();
        }
    }
    if let Some(rest) = trimmed.strip_prefix("packages.") {
        if let Some((_, attr)) = rest.split_once('.') {
            return attr.to_string();
        }
    }
    trimmed.to_string()
}

pub fn infer_category(attr: &str, desc: &str) -> Category {
    let hay = format!(
        "{} {}",
        attr.to_ascii_lowercase(),
        desc.to_ascii_lowercase()
    );
    if hay.contains("browser")
        || hay.contains("firefox")
        || hay.contains("chromium")
        || hay.contains("chat")
        || hay.contains("mail")
        || hay.contains("messenger")
        || hay.contains("discord")
        || hay.contains("telegram")
        || hay.contains("signal")
        || hay.contains("thunderbird")
    {
        Category::Internet
    } else if hay.contains("compiler")
        || hay.contains("rust")
        || hay.contains("golang")
        || hay.contains("node")
        || hay.contains("python")
        || hay.contains("git")
        || hay.contains("editor")
        || hay.contains("ide")
        || hay.contains("vim")
        || hay.contains("vscode")
        || hay.contains("zed")
        || hay.contains("docker")
        || hay.contains("language server")
    {
        Category::Development
    } else if hay.contains("video")
        || hay.contains("audio")
        || hay.contains("music")
        || hay.contains("image")
        || hay.contains("photo")
        || hay.contains("graphics")
        || hay.contains("player")
        || hay.contains("blender")
        || hay.contains("gimp")
        || hay.contains("inkscape")
        || hay.contains("obs")
        || hay.contains("mpv")
        || hay.contains("vlc")
    {
        Category::Media
    } else if hay.contains("office")
        || hay.contains("document")
        || hay.contains("pdf")
        || hay.contains("markdown")
        || hay.contains("note")
        || hay.contains("spreadsheet")
        || hay.contains("obsidian")
        || hay.contains("libreoffice")
    {
        Category::Office
    } else {
        Category::System
    }
}

pub fn parse_nix_search_json(raw: &str, query: &str) -> Result<Vec<PackageEntry>, String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid nix search JSON: {e}"))?;
    let Some(obj) = val.as_object() else {
        return Ok(Vec::new());
    };
    let q_low = query.to_ascii_lowercase();
    let mut scored: Vec<(i32, PackageEntry)> = Vec::new();

    for (key, meta) in obj {
        if !meta.is_object() {
            continue;
        }
        let attr = normalize_nixpkgs_attr(key);
        let pname = meta
            .get("pname")
            .and_then(Value::as_str)
            .unwrap_or(&attr)
            .to_string();
        let version = meta
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let description = meta
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let cat = infer_category(&attr, &description);

        let attr_low = attr.to_ascii_lowercase();
        let mut score = 0i32;
        if attr_low == q_low || pname.eq_ignore_ascii_case(&q_low) {
            score += 1000;
        } else if attr_low.starts_with(&q_low) {
            score += 500;
        } else if attr_low.contains(&q_low) {
            score += 200;
        }
        // Prefer top-level attrs over deep sub-package sets (e.g. `ripgrep` before `haskellPackages.ripgrep`)
        score -= (attr.matches('.').count() as i32) * 80;
        score -= (attr.len().min(60) as i32) * 2;

        scored.push((
            score,
            PackageEntry {
                attr,
                name: pname,
                version,
                description,
                category: cat,
                profile_element: None,
                in_system: false,
            },
        ));
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.attr.cmp(&b.1.attr)));
    Ok(scored.into_iter().take(60).map(|(_, p)| p).collect())
}

fn current_nix_system() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "aarch64-linux",
        "riscv64" => "riscv64-linux",
        "x86" => "i686-linux",
        _ => "x86_64-linux",
    }
}

fn nix_string_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '$' if chars.peek() == Some(&'{') => {
                out.push_str("\\${");
                chars.next();
            }
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn parse_meminfo_available_mib(raw: &str) -> u64 {
    let mut mem_avail_kib = 0u64;
    let mut swap_free_kib = 0u64;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemAvailable:") {
            if let Some(val) = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok())
            {
                mem_avail_kib = val;
            }
        } else if let Some(rest) = line.strip_prefix("SwapFree:") {
            if let Some(val) = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok())
            {
                swap_free_kib = val;
            }
        }
    }
    (mem_avail_kib.saturating_add(swap_free_kib)) / 1024
}

fn has_enough_mem_for_full_nix_search() -> bool {
    // Full `nix search nixpkgs` evaluates all ~114k derivations (~4.5 GiB peak RSS on cold cache).
    // Only invoke it when the system has >= 6 GiB of available RAM + swap so 4 GiB VMs never OOM.
    fs::read_to_string("/proc/meminfo")
        .ok()
        .map(|raw| parse_meminfo_available_mib(&raw) >= 6144)
        .unwrap_or(false)
}

/// Builds a lightweight Nix `--apply` expression that searches top-level `legacyPackages`
/// attribute names plus common desktop package sets (`kdePackages`, `xfce`, `mate`, `lxqt`, and
/// any explicit `<set>.*` prefix in the query) without forcing all 114k derivations into RAM.
/// Peak RSS stays around ~120 MiB and latency around ~0.2s (vs ~4.5 GiB / ~18s for `nix search`).
fn build_fast_eval_search_expr(query: &str) -> String {
    let q_low = query.trim().to_ascii_lowercase();
    let q_lit = nix_string_literal(&q_low);

    let mut sub_sets: Vec<String> = vec![
        "kdePackages".to_string(),
        "xfce".to_string(),
        "mate".to_string(),
        "lxqt".to_string(),
    ];
    for tok in query.split_whitespace() {
        if let Some((prefix, _)) = tok.split_once('.') {
            if !prefix.is_empty() && !sub_sets.iter().any(|s| s == prefix) {
                sub_sets.push(prefix.to_string());
            }
        }
    }
    let sub_sets_nix = sub_sets
        .iter()
        .map(|s| nix_string_literal(s))
        .collect::<Vec<_>>()
        .join(" ");

    format!(
        r#"pkgs: let
  lib = pkgs.lib;
  rawQ = {q_lit};
  tokens = builtins.filter (t: t != "") (lib.splitString " " rawQ);
  matchesAll = s: let l = lib.toLower s; in builtins.all (t: lib.hasInfix t l) tokens;
  q = lib.concatStringsSep " " tokens;
  topMatches = builtins.filter matchesAll (builtins.attrNames pkgs);
  subSets = [ {sub_sets_nix} ];
  subMatches = builtins.concatMap (setName:
    let ev = builtins.tryEval (pkgs.${{setName}} or null);
    in if ev.success && builtins.isAttrs ev.value then
      map (n: "${{setName}}.${{n}}") (builtins.filter (n: matchesAll n || matchesAll "${{setName}}.${{n}}") (builtins.attrNames ev.value))
    else []
  ) subSets;
  allMatches = lib.unique (topMatches ++ subMatches);
  isExact = n: let l = lib.toLower n; in l == q || lib.hasSuffix ".${{q}}" l;
  isPref = n: let l = lib.toLower n; in !isExact n && lib.hasPrefix q l;
  exact = builtins.filter isExact allMatches;
  pref = builtins.filter isPref allMatches;
  rest = builtins.filter (n: !isExact n && !isPref n) allMatches;
  picked = lib.take 64 (exact ++ pref ++ rest);
  safeStr = expr: fallback:
    let ev = builtins.tryEval expr;
    in if ev.success && builtins.isString ev.value then builtins.unsafeDiscardStringContext ev.value else fallback;
  evalPkg = path:
    let
      parts = lib.splitString "." path;
      pEv = builtins.tryEval (lib.attrByPath parts null pkgs);
      isDrv = pEv.success && builtins.isAttrs pEv.value && (
        let tEv = builtins.tryEval (pEv.value.type or "");
        in tEv.success && tEv.value == "derivation"
      );
      val = if isDrv then
        let p = pEv.value; in {{
          pname = safeStr (p.pname or p.name or path) path;
          version = safeStr (p.version or "") "";
          description = safeStr (p.meta.description or "") "";
        }}
      else null;
    in {{ name = path; value = val; }};
in builtins.listToAttrs (map evalPkg picked)"#
    )
}

fn format_nix_failure(status: ExitStatus, stderr: &str, fallback_msg: &str) -> String {
    let err_line = stderr
        .lines()
        .map(str::trim)
        .rfind(|l| l.starts_with("error:") || l.starts_with("Error:"))
        .unwrap_or("");
    if let Some(sig) = status.signal() {
        let hint = if sig == 9 {
            "SIGKILL — likely out of memory"
        } else {
            "terminated by signal"
        };
        if !err_line.is_empty() {
            return format!("nix killed by signal {sig} ({hint}): {err_line}");
        }
        return format!("nix killed by signal {sig} ({hint})");
    }
    if !err_line.is_empty() {
        return err_line.to_string();
    }
    if !stderr.is_empty() {
        return stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or(fallback_msg)
            .trim()
            .to_string();
    }
    fallback_msg.to_string()
}

fn run_nix_nixpkgs_output_with_repair(args: &[&str]) -> Result<Output, String> {
    let mut cmd = nix_nixpkgs_cmd()?;
    let mut out = cmd.args(args).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if is_missing_store_path_err(&stderr) {
            let mut repair = nix_nixpkgs_cmd()?;
            repair.args(["--option", "eval-cache", "false"]);
            repair.args(args);
            repair.arg("--repair");
            out = repair.output().map_err(|e| e.to_string())?;
            if !out.status.success() {
                let repair_stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if is_repair_privilege_err(&repair_stderr) {
                    let mut refresh = nix_nixpkgs_cmd()?;
                    refresh.args(["--option", "eval-cache", "false"]);
                    refresh.args(args);
                    refresh.arg("--refresh");
                    out = refresh.output().map_err(|e| e.to_string())?;
                }
            }
        }
    }
    Ok(out)
}

fn search_nixpkgs_fast_eval(query: &str) -> Result<Vec<PackageEntry>, String> {
    let expr = build_fast_eval_search_expr(query);
    let target = format!("nixpkgs#legacyPackages.{}", current_nix_system());
    let out = run_nix_nixpkgs_output_with_repair(&["eval", "--json", "--apply", &expr, &target])?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format_nix_failure(
            out.status,
            &stderr,
            "nix eval search failed",
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_nix_search_json(&stdout, query)
}

fn search_nixpkgs_full(query: &str) -> Result<Vec<PackageEntry>, String> {
    let out = run_nix_nixpkgs_output_with_repair(&["search", "nixpkgs", "--json", "--", query])?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format_nix_failure(out.status, &stderr, "nix search failed"));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_nix_search_json(&stdout, query)
}

fn search_nixpkgs(query: &str) -> Result<Vec<PackageEntry>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(curated_catalog());
    }
    // 1. Fast, low-memory live search over nixpkgs attribute names (~0.2s, ~120 MiB RAM).
    match search_nixpkgs_fast_eval(trimmed) {
        Ok(results) if !results.is_empty() => Ok(results),
        Ok(_) => {
            // Live nixpkgs is reachable, but no attr name matched (e.g. description query like "remote desktop").
            // Only fall through to full `nix search` when enough memory is available to avoid OOM.
            if has_enough_mem_for_full_nix_search() {
                if let Ok(full) = search_nixpkgs_full(trimmed) {
                    if !full.is_empty() {
                        return Ok(full);
                    }
                }
            }
            Ok(search_curated(trimmed))
        }
        Err(fast_err) => {
            if has_enough_mem_for_full_nix_search() {
                if let Ok(full) = search_nixpkgs_full(trimmed) {
                    return Ok(full);
                }
            }
            Err(fast_err)
        }
    }
}

/// Parses `nix profile list --json` in both modern Nix (object map `elements`) and legacy Nix (array `elements`).
fn parse_nix_profile_list_json(raw: &str) -> Result<Vec<InstalledProfilePkg>, String> {
    let bad = || vexel_i18n::t("store.err.profile_read");
    let val = serde_json::from_str::<Value>(raw).map_err(|_| bad())?;
    let elements = val.get("elements").ok_or_else(bad)?;
    let mut out = Vec::new();

    let extract_item = |key: String, item: &Value| -> InstalledProfilePkg {
        let attr_raw = item.get("attrPath").and_then(Value::as_str).unwrap_or(&key);
        let attr = normalize_nixpkgs_attr(attr_raw);
        let store_path = item
            .get("storePaths")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let active = item.get("active").and_then(Value::as_bool).unwrap_or(true);
        InstalledProfilePkg {
            element_key: key,
            attr,
            store_path,
            active,
        }
    };

    if let Some(map) = elements.as_object() {
        for (k, item) in map {
            if !item.is_object() {
                return Err(bad());
            }
            out.push(extract_item(k.clone(), item));
        }
    } else if let Some(arr) = elements.as_array() {
        for (idx, item) in arr.iter().enumerate() {
            if !item.is_object() {
                return Err(bad());
            }
            out.push(extract_item(idx.to_string(), item));
        }
    } else {
        return Err(bad());
    }

    out.sort_by_key(|a| a.attr.to_ascii_lowercase());
    Ok(out)
}

fn user_profile_list() -> Result<Vec<InstalledProfilePkg>, String> {
    let nix = find_nix_binary().ok_or_else(|| vexel_i18n::t("store.err.no_nix"))?;
    let output = vexel_protocol::sys::run_cmd_timeout(
        &nix,
        &[
            "--extra-experimental-features",
            "nix-command flakes",
            "profile",
            "list",
            "--json",
        ],
        Duration::from_secs(15),
    )
    .filter(|out| out.status.success())
    .ok_or_else(|| vexel_i18n::t("store.err.profile_read"))?;
    parse_nix_profile_list_json(&String::from_utf8_lossy(&output.stdout))
}

fn managed_profile_list() -> Result<Vec<InstalledProfilePkg>, String> {
    let mut list = Vec::new();
    if vexel_protocol::is_vexel_os_managed_available() {
        let managed = vexel_protocol::VexelManagedConfig::load_from_path(Path::new(
            vexel_protocol::VEXEL_MANAGED_NIX_PATH,
        ))?;
        for attr in managed.packages {
            list.push(InstalledProfilePkg {
                element_key: format!("managed:{attr}"),
                attr,
                store_path: vexel_protocol::VEXEL_MANAGED_NIX_PATH.to_string(),
                active: true,
            });
        }
    }
    Ok(list)
}

// An initial catalogue can still display managed apps when Nix is unavailable.
fn query_profile_list() -> Vec<InstalledProfilePkg> {
    let mut list = user_profile_list().unwrap_or_default();
    list.extend(managed_profile_list().unwrap_or_default());
    list
}

fn checked_profile_list() -> Result<Vec<InstalledProfilePkg>, String> {
    let mut list = user_profile_list()?;
    list.extend(managed_profile_list()?);
    Ok(list)
}

/// Converts a Unix timestamp (seconds since 1970-01-01 UTC) into `YYYY-MM-DD`.
pub(crate) fn format_unix_date_ymd(secs: i64) -> String {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}")
}

fn parse_os_release_pretty_name(raw: &str) -> String {
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
            return rest.trim().trim_matches('"').trim_matches('\'').to_string();
        }
    }
    String::new()
}

/// Parses `flake.lock` JSON to extract the `nixpkgs` branch/ref and last-modified date (`YYYY-MM-DD`).
fn parse_flake_lock_nixpkgs_meta(raw: &str) -> (String, String) {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return (String::new(), String::new());
    };
    let Some(nodes) = val.get("nodes").and_then(Value::as_object) else {
        return (String::new(), String::new());
    };

    // Resolve root's nixpkgs input name if present, else fall back to "nixpkgs".
    let nixpkgs_key = nodes
        .get("root")
        .and_then(|r| r.get("inputs"))
        .and_then(|i| i.get("nixpkgs"))
        .and_then(Value::as_str)
        .unwrap_or("nixpkgs");

    let Some(node) = nodes.get(nixpkgs_key) else {
        return (String::new(), String::new());
    };

    let ref_name = node
        .get("original")
        .and_then(|o| o.get("ref"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let date = node
        .get("locked")
        .and_then(|l| l.get("lastModified"))
        .and_then(Value::as_i64)
        .map(format_unix_date_ymd)
        .unwrap_or_default();

    (ref_name, date)
}

pub(crate) fn is_running_on_live_iso() -> bool {
    let mounts_raw = fs::read_to_string("/proc/mounts").unwrap_or_default();
    detect_live_iso_from_mounts(
        &mounts_raw,
        Path::new("/nix/.ro-store").exists() || Path::new("/iso").exists(),
    )
}

fn detect_live_iso_from_mounts(mounts_raw: &str, ro_store_exists: bool) -> bool {
    if ro_store_exists {
        return true;
    }
    for line in mounts_raw.lines() {
        let mut parts = line.split_whitespace();
        let _dev = parts.next();
        let target = parts.next();
        let fstype = parts.next();
        if target == Some("/") && matches!(fstype, Some("tmpfs" | "overlay" | "squashfs")) {
            return true;
        }
    }
    false
}

fn parse_generation_number(name: &str) -> Option<u32> {
    name.strip_prefix("system-")?
        .strip_suffix("-link")?
        .parse::<u32>()
        .ok()
}

fn query_nix_system_info(profile_pkg_count: usize) -> NixSystemInfo {
    let is_nixos = Path::new("/etc/NIXOS").exists();
    let os_pretty_name = fs::read_to_string("/etc/os-release")
        .ok()
        .map(|raw| parse_os_release_pretty_name(&raw))
        .unwrap_or_default();

    let mut info = NixSystemInfo {
        install_target: InstallTarget::current(),
        profile_pkg_count,
        is_nixos,
        os_pretty_name,
        ..NixSystemInfo::default()
    };

    if let Some(nix_bin) = find_nix_binary() {
        info.nix_available = true;
        if let Ok(out) = Command::new(&nix_bin).arg("--version").output() {
            if out.status.success() {
                info.nix_version = String::from_utf8_lossy(&out.stdout).trim().to_string();
            }
        }
    }

    // Detect NixOS config layout (Live-ISO vs Flake vs Channels)
    if is_nixos {
        let mounts_raw = fs::read_to_string("/proc/mounts").unwrap_or_default();
        let is_live = detect_live_iso_from_mounts(
            &mounts_raw,
            Path::new("/nix/.ro-store").exists() || Path::new("/iso").exists(),
        );
        let env_flake = std::env::var("VEXEL_NIXOS_FLAKE")
            .ok()
            .filter(|s| !s.trim().is_empty());

        if is_live && env_flake.is_none() {
            info.config_mode = NixOsConfigMode::LiveIso;
        } else {
            let candidate_flake = env_flake.unwrap_or_else(|| "/etc/nixos".to_string());
            let flake_file = Path::new(&candidate_flake).join("flake.nix");
            if flake_file.is_file() {
                info.config_mode = NixOsConfigMode::Flake;
                info.flake_dir = candidate_flake.clone();
                let lock_file = Path::new(&candidate_flake).join("flake.lock");
                if let Ok(raw) = fs::read_to_string(&lock_file) {
                    let (ref_name, date) = parse_flake_lock_nixpkgs_meta(&raw);
                    info.nixpkgs_ref = ref_name;
                    info.flake_lock_date = date;
                }
            } else if Path::new("/etc/nixos/configuration.nix").is_file() {
                info.config_mode = NixOsConfigMode::Channels;
            } else {
                info.config_mode = NixOsConfigMode::Unconfigured;
            }
        }
    } else {
        info.config_mode = NixOsConfigMode::NotNixOs;
    }

    // Count NixOS system generations cleanly from /nix/var/nix/profiles
    if let Ok(entries) = fs::read_dir("/nix/var/nix/profiles") {
        let mut gens: Vec<u32> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(n) = parse_generation_number(&name) {
                gens.push(n);
            }
        }
        gens.sort_unstable();
        info.generation_count = gens.len();

        let active_gen = fs::read_link("/nix/var/nix/profiles/system")
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .and_then(|name| parse_generation_number(&name))
            .or_else(|| gens.last().copied());

        if let Some(gen_num) = active_gen {
            info.current_generation = format!("#{gen_num}");
        }
        info.can_rollback = info.generation_count >= 2 && info.config_mode.can_update_system();
    }

    if let Ok(entries) = fs::read_dir("/nix/store") {
        info.store_path_count = entries.count();
    }

    info
}

pub fn detect_system_binaries() -> HashSet<String> {
    let mut bins = HashSet::new();
    for dir in ["/run/current-system/sw/bin", "/usr/bin"] {
        if let Ok(entries) = fs::read_dir(dir) {
            for e in entries.flatten() {
                bins.insert(e.file_name().to_string_lossy().to_ascii_lowercase());
            }
        }
    }
    bins
}

fn binary_aliases_for_attr(attr_lower: &str) -> &'static [&'static str] {
    match attr_lower {
        "ripgrep" => &["rg"],
        "neovim" => &["nvim"],
        "helix" => &["hx"],
        "zed-editor" => &["zeditor", "zed"],
        "vscode" => &["code"],
        "obs-studio" => &["obs"],
        "libreoffice-fresh" | "libreoffice-qt" => &["libreoffice", "soffice"],
        "telegram-desktop" => &["telegram-desktop", "telegram"],
        "nextcloud-client" => &["nextcloud"],
        "google-chrome" => &["google-chrome-stable", "google-chrome"],
        "fd" => &["fd", "fdfind"],
        _ => &[],
    }
}

pub fn apply_install_state(
    entries: &mut [PackageEntry],
    installed: &[InstalledProfilePkg],
    sys_bins: &HashSet<String>,
) {
    // Two flakes or versions can expose the same attribute. The Installed tab
    // already selected an exact element. Catalog entries have only an attr.
    let mut by_attr = HashMap::new();
    let mut elements = HashSet::new();
    for p in installed {
        by_attr
            .entry(p.attr.as_str())
            .or_insert(p.element_key.as_str());
        elements.insert((p.attr.as_str(), p.element_key.as_str()));
    }
    for e in entries {
        let key = e.attr.to_ascii_lowercase();
        if !e
            .profile_element
            .as_deref()
            .is_some_and(|id| elements.contains(&(e.attr.as_str(), id)))
        {
            e.profile_element = by_attr.get(e.attr.as_str()).map(|id| (*id).to_owned());
        }
        e.in_system = sys_bins.contains(&key)
            || binary_aliases_for_attr(&key)
                .iter()
                .any(|alias| sys_bins.contains(*alias));
    }
}

pub fn search_curated(query: &str) -> Vec<PackageEntry> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return curated_catalog();
    }
    curated_catalog()
        .into_iter()
        .filter(|p| {
            p.attr.to_ascii_lowercase().contains(&q)
                || p.name.to_ascii_lowercase().contains(&q)
                || p.description.to_ascii_lowercase().contains(&q)
        })
        .collect()
}

pub fn curated_catalog() -> Vec<PackageEntry> {
    let rows: &[(&str, &str, &str, Category)] = &[
        // Internet & Communication
        (
            "firefox",
            "Firefox",
            "Fast, privacy-respecting open-source web browser",
            Category::Internet,
        ),
        (
            "chromium",
            "Chromium",
            "Open-source web browser project behind Chrome",
            Category::Internet,
        ),
        (
            "thunderbird",
            "Thunderbird",
            "Full-featured email, calendar and RSS client",
            Category::Internet,
        ),
        (
            "vesktop",
            "Vesktop",
            "Wayland-friendly Discord client with Vencord",
            Category::Internet,
        ),
        (
            "telegram-desktop",
            "Telegram Desktop",
            "Fast cross-platform messaging client",
            Category::Internet,
        ),
        (
            "signal-desktop",
            "Signal Desktop",
            "End-to-end encrypted private messenger",
            Category::Internet,
        ),
        // Development
        (
            "vscode",
            "Visual Studio Code",
            "Extensible code editor with Wayland support",
            Category::Development,
        ),
        (
            "zed-editor",
            "Zed",
            "High-performance GPU-accelerated Rust code editor",
            Category::Development,
        ),
        (
            "neovim",
            "Neovim",
            "Hyperextensible Vim-based text editor",
            Category::Development,
        ),
        (
            "helix",
            "Helix",
            "Post-modern modal text editor written in Rust",
            Category::Development,
        ),
        (
            "lazygit",
            "Lazygit",
            "Simple terminal UI for Git workflows",
            Category::Development,
        ),
        (
            "gh",
            "GitHub CLI",
            "Official GitHub command-line tool",
            Category::Development,
        ),
        (
            "go",
            "Go",
            "Statically typed compiled systems & cloud language",
            Category::Development,
        ),
        (
            "nodejs",
            "Node.js",
            "JavaScript runtime built on V8",
            Category::Development,
        ),
        (
            "docker",
            "Docker",
            "Container runtime and CLI toolchain",
            Category::Development,
        ),
        // Media & Graphics
        (
            "mpv",
            "mpv",
            "Lightweight hardware-accelerated media player",
            Category::Media,
        ),
        (
            "vlc",
            "VLC",
            "Cross-platform multimedia player & streamer",
            Category::Media,
        ),
        (
            "gimp",
            "GIMP",
            "GNU Image Manipulation Program",
            Category::Media,
        ),
        (
            "inkscape",
            "Inkscape",
            "Vector graphics editor (SVG)",
            Category::Media,
        ),
        (
            "obs-studio",
            "OBS Studio",
            "Screen recording and live streaming studio",
            Category::Media,
        ),
        (
            "blender",
            "Blender",
            "3D creation suite for modeling and animation",
            Category::Media,
        ),
        (
            "spotify",
            "Spotify",
            "Music streaming desktop client",
            Category::Media,
        ),
        // System & CLI Power Tools
        (
            "btop",
            "btop",
            "Modern TUI resource and GPU monitor",
            Category::System,
        ),
        (
            "ripgrep",
            "ripgrep",
            "Blazing-fast recursive regex search tool (rg)",
            Category::System,
        ),
        (
            "fd",
            "fd",
            "Fast and user-friendly alternative to find",
            Category::System,
        ),
        (
            "fzf",
            "fzf",
            "General-purpose command-line fuzzy finder",
            Category::System,
        ),
        (
            "bat",
            "bat",
            "Cat clone with syntax highlighting and Git integration",
            Category::System,
        ),
        (
            "eza",
            "eza",
            "Modern replacement for ls with icons and Git status",
            Category::System,
        ),
        (
            "nh",
            "nh (Nix Helper)",
            "Clean CLI wrapper for nixos-rebuild & garbage collection",
            Category::System,
        ),
        (
            "tailscale",
            "Tailscale",
            "Zero-config WireGuard mesh VPN",
            Category::System,
        ),
        (
            "keepassxc",
            "KeePassXC",
            "Offline cross-platform password manager",
            Category::System,
        ),
        // Office & Productivity
        (
            "libreoffice-fresh",
            "LibreOffice",
            "Complete open-source office suite",
            Category::Office,
        ),
        (
            "obsidian",
            "Obsidian",
            "Local-first Markdown knowledge base and notes",
            Category::Office,
        ),
        (
            "zathura",
            "Zathura",
            "Minimal keyboard-driven PDF & document viewer",
            Category::Office,
        ),
        (
            "nextcloud-client",
            "Nextcloud Client",
            "Desktop file synchronization for Nextcloud",
            Category::Office,
        ),
    ];

    rows.iter()
        .map(|&(attr, name, desc, category)| PackageEntry {
            attr: attr.to_string(),
            name: name.to_string(),
            version: "nixpkgs".to_string(),
            description: desc.to_string(),
            category,
            profile_element: None,
            in_system: false,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A worker whose commands are run by `run` instead of touching the system.
    fn fake_worker(run: impl Fn(WorkerCmd, &Sender<WorkerEvent>) + Send + 'static) -> StoreWorker {
        let (cmd_tx, cmd_rx) = mpsc::channel::<QueuedCmd>();
        let (evt_tx, evt_rx) = mpsc::channel();
        thread::spawn(move || {
            while let Ok((cmd, _change)) = cmd_rx.recv() {
                run(cmd, &evt_tx);
            }
        });
        StoreWorker {
            cmd_tx,
            evt_rx,
            wake_rx: None,
            changes: Arc::new(AtomicUsize::new(0)),
        }
    }

    #[test]
    fn a_running_change_is_waited_for_after_the_window_is_gone() {
        let done = std::env::temp_dir().join(format!("vexel-store-done-{}", std::process::id()));
        let _ = fs::remove_file(&done);
        let marker = done.clone();
        let worker = fake_worker(move |cmd, tx| {
            let WorkerCmd::Install { attr, .. } = cmd else {
                return;
            };
            // Output before and after a pause, the last line, then a step that must still run.
            let mut sh = Command::new("sh");
            sh.args([
                "-euc",
                "echo a; sleep 0.4; echo b >&2; echo done > \"$1\"",
                "sh",
            ])
            .arg(&marker);
            let ok = run_cmd_streaming_both(sh, tx).is_ok();
            let _ = tx.send(WorkerEvent::TaskFinished { ok, message: attr });
        });
        assert!(!worker.is_changing());
        assert_eq!(worker.wait_for_changes(), None);
        worker
            .enqueue(
                WorkerCmd::Install {
                    attr: "hello".into(),
                    target: InstallTarget::Profile,
                },
                &mut None,
            )
            .unwrap();
        assert!(worker.is_changing());
        assert_eq!(worker.wait_for_changes(), Some((true, "hello".into())));
        assert!(!worker.is_changing());
        assert!(done.exists(), "the script did not reach its last step");
        let _ = fs::remove_file(&done);
    }

    #[test]
    fn looking_something_up_does_not_keep_the_store_running() {
        let worker = fake_worker(|_, _| thread::sleep(Duration::from_secs(5)));
        let mut busy = None;
        worker
            .enqueue(WorkerCmd::Search("fire".into()), &mut busy)
            .unwrap();
        worker.enqueue(WorkerCmd::CheckFirmware, &mut busy).unwrap();
        assert!(!worker.is_changing());
    }

    #[test]
    fn install_target_follows_the_button_and_cannot_switch_while_queued() {
        use InstallTarget::{ManagedSystem, Profile};
        assert_ne!(Profile.button(), ManagedSystem.button());
        assert_ne!(
            Profile.installing("hello"),
            ManagedSystem.installing("hello")
        );
        assert_ne!(Profile.installed("hello"), ManagedSystem.installed("hello"));
        assert!(Profile.check(ManagedSystem).is_err());
        assert!(ManagedSystem.check(Profile).is_err());
        assert!(Profile.check(Profile).is_ok());
        assert!(ManagedSystem.check(ManagedSystem).is_ok());
    }

    #[test]
    fn confirmations_reserve_the_worker_even_before_the_first_job_starts() {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let worker = StoreWorker {
            cmd_tx,
            evt_rx: mpsc::channel().1,
            wake_rx: None,
            changes: Arc::new(AtomicUsize::new(0)),
        };
        for cmd in [
            WorkerCmd::GarbageCollect,
            WorkerCmd::SystemUpdate { boot_only: false },
            WorkerCmd::SystemRollback,
            WorkerCmd::InstallFirmware {
                device_id: "device".into(),
                name: "Keyboard".into(),
                needs_reboot: false,
            },
        ] {
            let mut busy = None;
            assert!(worker.enqueue(cmd.clone(), &mut busy).unwrap());
            assert!(busy.is_some() && worker.is_changing());
            assert!(!worker.enqueue(cmd, &mut busy).unwrap());
            assert_eq!(cmd_rx.try_iter().count(), 1);
            assert!(!worker.is_changing());
        }
        drop(cmd_rx);
        let mut busy = None;
        assert!(worker
            .enqueue(WorkerCmd::SystemRollback, &mut busy)
            .is_err());
        assert!(busy.is_none() && !worker.is_changing());
    }

    #[test]
    fn only_one_store_changes_the_system_at_a_time() {
        let path = std::env::temp_dir().join(format!("vexel-store-lock-{}", std::process::id()));
        let first = ChangeLock::acquire(Some(&path)).expect("free");
        assert!(ChangeLock::acquire(Some(&path)).is_none());
        drop(first);
        assert!(ChangeLock::acquire(Some(&path)).is_some());
        // Without a place for the lock file the Store still works.
        assert!(ChangeLock::acquire(None).is_some());
        assert!(ChangeLock::acquire(Some(Path::new("/nonexistent/x"))).is_some());
        let _ = fs::remove_file(&path);
    }

    /// Writes a runnable script through a child process. If this process wrote it itself, a test on
    /// another thread that starts a program at that moment would inherit the open file, and running
    /// the script would fail with "Text file busy".
    fn write_script(path: &std::path::Path, text: &str) {
        use std::io::Write;
        let mut child = std::process::Command::new("sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(text.as_bytes()).unwrap();
        drop(stdin);
        assert!(child.wait().unwrap().success());
    }

    /// A flake folder with a `flake.lock`, a system profile and stand-ins for `nix` and
    /// `nixos-rebuild`; `rebuild` is what the latter does.
    fn update_fixture(name: &str, rebuild: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vexel-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["bin", "flake", "old", "new"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        fs::write(dir.join("flake/flake.lock"), "old lock").unwrap();
        std::os::unix::fs::symlink(dir.join("old"), dir.join("profile")).unwrap();
        let nix = "case \"$*\" in *'flake update') printf 'new lock' > flake.lock;; esac";
        let rebuild = format!("cd '{}'\n{rebuild}", dir.display());
        for (tool, body) in [("nix", nix), ("nixos-rebuild", &rebuild)] {
            let path = dir.join("bin").join(tool);
            write_script(&path, &format!("#!/bin/sh\n{body}\n"));
        }
        dir
    }

    fn lock_after_root_update(name: &str, rebuild: &str) -> (bool, String) {
        let dir = update_fixture(name, rebuild);
        let script = FLAKE_UPDATE_SCRIPT
            .replace(
                "/run/wrappers/bin:",
                &format!("{}:/run/wrappers/bin:", dir.join("bin").display()),
            )
            .replace(
                "/nix/var/nix/profiles/system",
                &dir.join("profile").display().to_string(),
            );
        let flake = dir.join("flake");
        let out = Command::new("sh")
            .args(["-c", &script, "sh", "ref", "switch"])
            .arg(&flake)
            .arg("1")
            .output()
            .unwrap();
        let lock = fs::read_to_string(flake.join("flake.lock")).unwrap();
        // No backup is left behind either way.
        assert_eq!(fs::read_dir(&flake).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
        (out.status.success(), lock)
    }

    #[test]
    fn a_failed_system_update_puts_flake_lock_back() {
        assert_eq!(
            lock_after_root_update("root-fail", "echo 'error: no' >&2; exit 1"),
            (false, "old lock".into())
        );
        assert_eq!(
            lock_after_root_update("root-ok", "ln -sfn \"$PWD/new\" profile"),
            (true, "new lock".into())
        );
        // Switched, but a service did not start: the system was built from the new file.
        assert_eq!(
            lock_after_root_update("root-switched", "ln -sfn \"$PWD/new\" profile; exit 4"),
            (false, "new lock".into())
        );
    }

    #[test]
    fn a_cancelled_password_prompt_puts_the_users_flake_lock_back() {
        let dir = update_fixture("user", "");
        let (flake, profile) = (dir.join("flake"), dir.join("profile"));
        let lock = flake.join("flake.lock");
        let update = || fs::write(&lock, "new lock").map_err(|e| e.to_string());
        let cancelled = || Err("cancelled".to_string());
        let read = || fs::read_to_string(&lock).unwrap();

        assert!(update_flake_then_rebuild(&flake, &profile, update, cancelled).is_err());
        assert_eq!(read(), "old lock");
        // Edited by someone else in the meantime: left alone.
        let edited = || {
            fs::write(&lock, "mine").unwrap();
            Err("cancelled".to_string())
        };
        assert!(update_flake_then_rebuild(&flake, &profile, update, edited).is_err());
        assert_eq!(read(), "mine");
        assert!(update_flake_then_rebuild(&flake, &profile, update, || Ok(())).is_ok());
        assert_eq!(read(), "new lock");
        // A failed update leaves no backup either, and a linked file stays a link.
        assert!(update_flake_then_rebuild(&flake, &profile, cancelled, || Ok(())).is_err());
        assert_eq!(fs::read_dir(&flake).unwrap().count(), 1);
        let real = dir.join("dotfiles.lock");
        fs::write(&real, "old lock").unwrap();
        fs::remove_file(&lock).unwrap();
        std::os::unix::fs::symlink(&real, &lock).unwrap();
        assert!(update_flake_then_rebuild(&flake, &profile, update, cancelled).is_err());
        assert_eq!(fs::read_to_string(&real).unwrap(), "old lock");
        assert!(fs::symlink_metadata(&lock).unwrap().is_symlink());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn programs_without_a_window_are_tried_in_a_terminal() {
        let dir = std::env::temp_dir().join(format!("vexel-store-apps-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let out = |name: &str, entries: &[(&str, &str)]| {
            let apps = dir.join(name).join("share/applications");
            fs::create_dir_all(&apps).unwrap();
            for (file, text) in entries {
                fs::write(apps.join(file), text).unwrap();
            }
            vec![dir.join(name)]
        };
        let gui = "[Desktop Entry]\nExec=x\nTerminal=false\n";
        let tui = "[Desktop Entry]\nExec=btop\nTerminal=true\n";
        assert!(has_window(&out("gimp", &[("gimp.desktop", gui)])));
        assert!(has_window(&out(
            "vim",
            &[("a.desktop", tui), ("b.desktop", gui)]
        )));
        assert!(!has_window(&out("btop", &[("btop.desktop", tui)])));
        assert!(!has_window(&out("odd", &[("mimeinfo.cache", gui)])));
        assert!(!has_window(&[dir.join("ripgrep")]));
        let _ = fs::remove_dir_all(&dir);

        let mut run = Command::new("nix");
        run.args(["run", "nixpkgs#btop"])
            .env("NIXPKGS_ALLOW_UNFREE", "1");
        let term = in_terminal(&run);
        let args: Vec<_> = term.get_args().map(|a| a.to_string_lossy()).collect();
        assert_eq!(args[0], "-e");
        assert_eq!(args[args.len() - 3..], ["nix", "run", "nixpkgs#btop"]);
        assert_eq!(term.get_envs().count(), 1);
        // The part inside the terminal: the program with its arguments, then the hint.
        let out = Command::new("sh")
            .args(["-c", RUN_AND_WAIT_SCRIPT, "sh", "Press Enter"])
            .args(["printf", "%s|", "a b", "c"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "a b|c|\nPress Enter ");
    }

    #[test]
    fn a_program_that_gives_up_at_once_is_reported() {
        let sh = |script: &str| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            cmd
        };
        let patience = Duration::from_millis(400);
        let err = start_detached(sh("exit 3"), patience).unwrap_err();
        assert!(err.contains('3'), "{err}");
        assert_eq!(start_detached(sh("exit 0"), patience), Ok(()));
        assert_eq!(start_detached(sh("sleep 2; exit 3"), patience), Ok(()));
        let err = start_detached(Command::new("vexel-no-such-program"), patience).unwrap_err();
        assert!(err.contains("vexel-no-such-program"), "{err}");
    }

    #[test]
    fn an_unfree_package_does_not_stop_the_whole_upgrade() {
        let refusal = "error: Package \u{2018}spotify-1.2\u{2019} in /nix/store/x has an unfree \
                       license (\u{2018}unfree\u{2019}), refusing to evaluate.";
        let mut tries = Vec::new();
        let res = with_unfree_if_needed(false, |allow| {
            tries.push(allow);
            if allow {
                Ok(())
            } else {
                Err(refusal.into())
            }
        });
        assert_eq!((res, tries), (Ok(()), vec![false, true]));
        // Any other error is reported right away.
        let mut tries = 0;
        let res = with_unfree_if_needed(false, |_| {
            tries += 1;
            Err("error: no network".into())
        });
        assert_eq!((res.is_err(), tries), (true, 1));
    }

    #[test]
    fn a_service_that_did_not_start_is_named_after_an_installation() {
        let run = |script: &str| {
            let (tx, rx) = mpsc::channel();
            let mut sh = Command::new("sh");
            sh.args(["-euc", script]);
            let trouble = run_managed_apply(sh, &tx);
            (trouble, rx.try_iter().count())
        };
        let marker = "echo '==> switched to the new system, but activating it reported errors' >&2";

        let units = "echo 'warning: the following units failed: foo.service' >&2";
        let (trouble, lines) = run(&format!("echo building; {units}; {marker}"));
        assert_eq!(lines, 3, "all output is still shown");
        let end = finished_change("ripgrep installed".into(), trouble.unwrap());
        let WorkerEvent::TaskFinished { ok, message } = end else {
            unreachable!()
        };
        assert!(!ok, "the message must stay");
        assert!(message.starts_with("ripgrep installed"), "{message}");
        assert!(message.contains("foo.service"), "{message}");

        assert!(matches!(run(marker).0, Ok(Some(_))));
        assert_eq!(run("echo building").0, Ok(None));
        assert!(run("echo 'error: boom' >&2; exit 1").0.is_err());
        let end = finished_change("ripgrep installed".into(), None);
        assert!(matches!(end, WorkerEvent::TaskFinished { ok: true, .. }));
    }

    #[test]
    fn output_that_is_no_utf8_does_not_stop_a_program() {
        let (tx, rx) = mpsc::channel();
        let mut sh = Command::new("sh");
        sh.args(["-euc", r"printf 'gr\374n\n'; sleep 0.1; echo a; echo b"]);
        run_cmd_streaming_both(sh, &tx).expect("runs to the end");
        assert_eq!(rx.try_iter().count(), 3);
    }

    #[test]
    fn parses_nix_search_json_and_ranks_exact_match_first() {
        let sample = r#"{
            "legacyPackages.x86_64-linux.haskellPackages.ripgrep-wrapper": {
                "pname": "ripgrep-wrapper",
                "version": "0.1.0",
                "description": "Haskell wrapper"
            },
            "nonDerivationHelper": null,
            "legacyPackages.x86_64-linux.ripgrep": {
                "pname": "ripgrep",
                "version": "14.1.1",
                "description": "Utility that combines usability of The Silver Searcher with raw speed of grep"
            }
        }"#;
        let parsed = parse_nix_search_json(sample, "ripgrep").unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].attr, "ripgrep");
        assert_eq!(parsed[0].version, "14.1.1");
        assert_eq!(parsed[0].nix_snippet(), "pkgs.ripgrep");
    }

    #[test]
    fn builds_safe_fast_eval_expr_and_parses_meminfo() {
        assert_eq!(nix_string_literal(r#"a"b\c${x}"#), r#""a\"b\\c\${x}""#);
        let expr = build_fast_eval_search_expr("python3Packages.requests");
        assert!(expr.contains("\"python3Packages\""));
        assert!(expr.contains("rawQ = \"python3packages.requests\""));

        let mem_4g = "MemTotal:        4020000 kB\nMemAvailable:    3100000 kB\nSwapFree:              0 kB\n";
        assert_eq!(parse_meminfo_available_mib(mem_4g), 3027);

        let mem_8g = "MemTotal:        8040000 kB\nMemAvailable:    5120000 kB\nSwapFree:        2048000 kB\n";
        assert_eq!(parse_meminfo_available_mib(mem_8g), 7000);
    }

    #[test]
    fn refresh_does_not_confuse_a_failed_profile_read_with_an_empty_profile() {
        for raw in [
            "",
            "{}",
            r#"{"elements": false}"#,
            r#"{"elements":{"first":null}}"#,
        ] {
            assert!(parse_nix_profile_list_json(raw).is_err());
        }
        assert!(parse_nix_profile_list_json(r#"{"elements":{}}"#)
            .unwrap()
            .is_empty());
        assert!(WorkerCmd::RefreshInstalled.task_label().is_some());
        assert!(WorkerCmd::RefreshSystemInfo.task_label().is_none());
    }

    #[test]
    fn parses_both_modern_and_legacy_nix_profile_list_json() {
        let modern = r#"{
            "elements": {
                "ripgrep": {
                    "active": true,
                    "attrPath": "legacyPackages.x86_64-linux.ripgrep",
                    "storePaths": ["/nix/store/abc-ripgrep-14.1.1"]
                }
            },
            "version": 3
        }"#;
        let pkgs = parse_nix_profile_list_json(modern).unwrap();
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].element_key, "ripgrep");
        assert_eq!(pkgs[0].attr, "ripgrep");

        let legacy = r#"{
            "elements": [
                {
                    "active": true,
                    "attrPath": "legacyPackages.x86_64-linux.fd",
                    "storePaths": ["/nix/store/def-fd-10.2.0"]
                }
            ],
            "version": 2
        }"#;
        let legacy_pkgs = parse_nix_profile_list_json(legacy).unwrap();
        assert_eq!(legacy_pkgs.len(), 1);
        assert_eq!(legacy_pkgs[0].element_key, "0");
        assert_eq!(legacy_pkgs[0].attr, "fd");
    }

    #[test]
    fn installed_rows_keep_their_own_keys_when_two_flakes_export_the_same_attr() {
        let installed = parse_nix_profile_list_json(
            r#"{"elements":{
            "first":{"attrPath":"packages.x86_64-linux.firefox","storePaths":["/first"]},
            "second":{"attrPath":"packages.x86_64-linux.firefox","storePaths":["/second"]},
            "other":{"attrPath":"packages.x86_64-linux.Firefox","storePaths":["/other"]}
        }}"#,
        )
        .unwrap();
        let mut rows = vec![search_curated("firefox")[0].clone(); 4];
        rows[0].profile_element = Some("first".into());
        rows[1].profile_element = Some("second".into());
        rows[2].attr = "Firefox".into();
        // A profile element's custom name is not another package's attribute.
        rows[3].attr = "first".into();
        apply_install_state(&mut rows, &installed, &HashSet::new());
        assert_eq!(rows[0].profile_element.as_deref(), Some("first"));
        assert_eq!(rows[1].profile_element.as_deref(), Some("second"));
        assert_eq!(rows[2].profile_element.as_deref(), Some("other"));
        assert_eq!(rows[3].profile_element, None);
    }

    #[test]
    fn unreadable_profiles_neither_authorize_removal_nor_confirm_success() {
        let list =
            parse_nix_profile_list_json(r#"{"elements":{"first":{"storePaths":["/first"]}}}"#)
                .unwrap();
        let package = &list[0];
        let failed = || Err("read failed".to_owned());
        let before = remove_profile_entry(package, failed, |_| panic!("no profile"));
        assert_eq!(before, (Err("read failed".into()), None));
        let mut queries = [Ok(list.clone()), failed()].into_iter();
        let after = remove_profile_entry(package, || queries.next().unwrap(), |_| Ok(()));
        assert_eq!(after, (Err("read failed".into()), None));
    }

    #[test]
    fn removing_one_profile_entry_never_retries_with_a_sibling_or_a_reused_key() {
        let list = parse_nix_profile_list_json(
            r#"{"elements":{
            "first":{"attrPath":"packages.x86_64-linux.note","storePaths":["/first"]},
            "second":{"attrPath":"packages.x86_64-linux.note","storePaths":["/second"]}
        }}"#,
        )
        .unwrap();
        let first = &list[0];
        let mut queries = [list.clone(), vec![list[1].clone()]].into_iter();
        let (result, remaining) = remove_profile_entry(
            first,
            || Ok(queries.next().unwrap()),
            |id| {
                assert_eq!(id, "first");
                Ok(())
            },
        );
        result.unwrap();
        assert_eq!(remaining.unwrap(), list[1..]);
        let mut changed = first.clone();
        changed.store_path = "/different".into();
        assert!(
            remove_profile_entry(first, || Ok(vec![changed.clone()]), |_| panic!("stale key"))
                .0
                .is_err()
        );
        assert!(remove_profile_entry(first, || Ok(list.clone()), |_| Ok(()))
            .0
            .is_err());
        let mut managed = first.clone();
        managed.element_key = "managed:note".into();
        assert!(!managed.managed());
        managed.store_path = vexel_protocol::VEXEL_MANAGED_NIX_PATH.to_string();
        assert!(managed.managed());
    }

    #[test]
    fn curated_catalog_filters_and_applies_install_state() {
        let mut list = search_curated("firefox");
        assert!(!list.is_empty());
        let installed = vec![InstalledProfilePkg {
            element_key: "firefox".into(),
            attr: "firefox".into(),
            store_path: "/nix/store/xyz-firefox".into(),
            active: true,
        }];
        apply_install_state(&mut list, &installed, &HashSet::new());
        assert!(list[0].is_installed());
        assert_eq!(list[0].profile_element.as_deref(), Some("firefox"));

        // Removing from installed profile immediately clears profile_element
        apply_install_state(&mut list, &[], &HashSet::new());
        assert!(!list[0].is_installed());
        assert!(list[0].profile_element.is_none());
    }

    #[test]
    fn finds_tools_in_later_dirs_and_skips_directories() {
        let base = std::env::temp_dir().join(format!("vexel-store-tools-{}", std::process::id()));
        let (empty, sys) = (base.join("empty"), base.join("sys"));
        fs::create_dir_all(&empty).unwrap();
        fs::create_dir_all(sys.join("nix")).unwrap();
        fs::write(sys.join("git"), "#!/bin/sh\n").unwrap();
        let dirs = || vec![PathBuf::new(), empty.clone(), sys.clone()];
        // A unit's PATH lacks git: the system profile further down the list still has it.
        assert_eq!(find_in_dirs("git", dirs()), Some(sys.join("git")));
        // A directory named like the tool is not the tool.
        assert_eq!(find_in_dirs("nix", dirs()), None);
        assert_eq!(find_in_dirs("curl", dirs()), None);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn detects_local_nixpkgs_registry_entries() {
        let with_existing_path = r#"{
            "flakes": [
                {
                    "exact": true,
                    "from": { "id": "nixpkgs", "type": "indirect" },
                    "to": { "path": "/", "type": "path" }
                }
            ],
            "version": 2
        }"#;
        assert!(registry_json_defines_nixpkgs(with_existing_path));

        let with_missing_path = r#"{
            "flakes": [
                {
                    "from": { "id": "nixpkgs", "type": "indirect" },
                    "to": { "path": "/nonexistent/vexel/nixpkgs", "type": "path" }
                }
            ]
        }"#;
        assert!(!registry_json_defines_nixpkgs(with_missing_path));

        let with_github = r#"{
            "flakes": [
                {
                    "from": { "id": "nixpkgs", "type": "indirect" },
                    "to": { "owner": "NixOS", "repo": "nixpkgs", "type": "github" }
                }
            ]
        }"#;
        assert!(registry_json_defines_nixpkgs(with_github));

        assert!(!registry_json_defines_nixpkgs(r#"{"flakes":[]}"#));
    }

    #[test]
    fn detects_missing_store_path_and_repair_privilege_errors() {
        assert!(is_missing_store_path_err(
            "error: store path '/nix/store/1d8qjg3cc8al2abwi2kzixbmcx9kdbfv-source.drv' does not exist"
        ));
        assert!(!is_missing_store_path_err("error: attribute 'foo' missing"));
        assert!(is_repair_privilege_err(
            "error: you are not privileged to repair paths"
        ));
        assert!(is_repair_privilege_err(
            "error: user 'ml' is not a trusted user"
        ));
    }

    #[test]
    fn formats_unix_dates_and_parses_flake_lock_meta() {
        assert_eq!(format_unix_date_ymd(0), "1970-01-01");
        assert_eq!(format_unix_date_ymd(1_796_541_329), "2026-12-06");

        let lock = r#"{
            "nodes": {
                "nixpkgs": {
                    "locked": { "lastModified": 1796541329 },
                    "original": { "owner": "NixOS", "ref": "nixos-26.11", "repo": "nixpkgs", "type": "github" }
                },
                "root": { "inputs": { "nixpkgs": "nixpkgs" } }
            }
        }"#;
        let (branch, date) = parse_flake_lock_nixpkgs_meta(lock);
        assert_eq!(branch, "nixos-26.11");
        assert_eq!(date, "2026-12-06");
    }

    #[test]
    fn detects_os_release_and_live_iso_mounts() {
        let os_rel = "NAME=NixOS\nPRETTY_NAME=\"NixOS 26.11 (Vicuna)\"\n";
        assert_eq!(parse_os_release_pretty_name(os_rel), "NixOS 26.11 (Vicuna)");

        let live_mounts = "none / tmpfs rw,relatime 0 0\n";
        assert!(detect_live_iso_from_mounts(live_mounts, false));

        let installed_mounts = "/dev/nvme0n1p2 / ext4 rw,relatime 0 0\n";
        assert!(!detect_live_iso_from_mounts(installed_mounts, false));
        assert!(detect_live_iso_from_mounts(installed_mounts, true));

        assert_eq!(parse_generation_number("system-42-link"), Some(42));
        assert_eq!(parse_generation_number("system"), None);
    }
}
