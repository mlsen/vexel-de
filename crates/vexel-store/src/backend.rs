use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use serde_json::Value;
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{IpcMethod, IpcRequest};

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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NixSystemInfo {
    pub nix_available: bool,
    pub nix_version: String,
    pub is_nixos: bool,
    pub generation_count: usize,
    pub current_generation: String,
    pub store_path_count: usize,
    pub profile_pkg_count: usize,
}

#[derive(Debug, Clone)]
pub enum WorkerCmd {
    RefreshInstalled,
    RefreshSystemInfo,
    Search(String),
    Install(String),
    Remove { element_key: String, attr: String },
    RunOnce(String),
    UpgradeAll,
    GarbageCollect,
}

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    InstalledLoaded(Vec<InstalledProfilePkg>),
    SystemInfoLoaded(NixSystemInfo),
    SearchResults {
        results: Vec<PackageEntry>,
        used_fallback: bool,
    },
    TaskStarted(String),
    TaskLog(String),
    TaskFinished {
        ok: bool,
        message: String,
    },
}

pub struct StoreWorker {
    cmd_tx: Sender<WorkerCmd>,
    evt_rx: Receiver<WorkerEvent>,
}

impl StoreWorker {
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvent>();

        let _ = thread::Builder::new()
            .name("vexel-store-worker".into())
            .spawn(move || {
                // Initial async load of installed profile packages + Nix system info
                let installed = query_profile_list();
                let _ = evt_tx.send(WorkerEvent::InstalledLoaded(installed.clone()));
                let sys = query_nix_system_info(installed.len());
                let _ = evt_tx.send(WorkerEvent::SystemInfoLoaded(sys));

                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        WorkerCmd::RefreshInstalled => {
                            let list = query_profile_list();
                            let count = list.len();
                            let _ = evt_tx.send(WorkerEvent::InstalledLoaded(list));
                            let _ = evt_tx.send(WorkerEvent::SystemInfoLoaded(
                                query_nix_system_info(count),
                            ));
                        }
                        WorkerCmd::RefreshSystemInfo => {
                            let list = query_profile_list();
                            let _ = evt_tx.send(WorkerEvent::SystemInfoLoaded(
                                query_nix_system_info(list.len()),
                            ));
                        }
                        WorkerCmd::Search(query) => {
                            let trimmed = query.trim().to_string();
                            let _ = evt_tx.send(WorkerEvent::TaskStarted(vexel_i18n::tf(
                                "store.status.searching",
                                &[("query", &trimmed)],
                            )));
                            match search_nixpkgs(&trimmed) {
                                Ok(results) => {
                                    let _ = evt_tx.send(WorkerEvent::SearchResults {
                                        results,
                                        used_fallback: false,
                                    });
                                    let _ = evt_tx.send(WorkerEvent::TaskFinished {
                                        ok: true,
                                        message: String::new(),
                                    });
                                }
                                Err(err) => {
                                    let fallback = search_curated(&trimmed);
                                    let _ = evt_tx.send(WorkerEvent::TaskLog(err));
                                    let _ = evt_tx.send(WorkerEvent::SearchResults {
                                        results: fallback,
                                        used_fallback: true,
                                    });
                                    let _ = evt_tx.send(WorkerEvent::TaskFinished {
                                        ok: true,
                                        message: vexel_i18n::t("store.status.search_fallback"),
                                    });
                                }
                            }
                        }
                        WorkerCmd::Install(attr) => {
                            let label = vexel_i18n::tf("store.status.installing", &[("pkg", &attr)]);
                            let _ = evt_tx.send(WorkerEvent::TaskStarted(label));
                            let res = run_nix_profile_add(&attr, &evt_tx);
                            let list = query_profile_list();
                            let count = list.len();
                            let _ = evt_tx.send(WorkerEvent::InstalledLoaded(list));
                            let _ = evt_tx.send(WorkerEvent::SystemInfoLoaded(
                                query_nix_system_info(count),
                            ));
                            match res {
                                Ok(()) => {
                                    let _ = evt_tx.send(WorkerEvent::TaskFinished {
                                        ok: true,
                                        message: vexel_i18n::tf(
                                            "store.status.install_ok",
                                            &[("pkg", &attr)],
                                        ),
                                    });
                                }
                                Err(err) => {
                                    let _ = evt_tx.send(WorkerEvent::TaskFinished {
                                        ok: false,
                                        message: vexel_i18n::tf(
                                            "store.status.action_err",
                                            &[("error", &err)],
                                        ),
                                    });
                                }
                            }
                        }
                        WorkerCmd::Remove { element_key, attr } => {
                            let label = vexel_i18n::tf("store.status.removing", &[("pkg", &attr)]);
                            let _ = evt_tx.send(WorkerEvent::TaskStarted(label));
                            let res = run_nix_streaming(
                                &["profile", "remove", &element_key],
                                &evt_tx,
                            );
                            let list = query_profile_list();
                            let count = list.len();
                            let _ = evt_tx.send(WorkerEvent::InstalledLoaded(list));
                            let _ = evt_tx.send(WorkerEvent::SystemInfoLoaded(
                                query_nix_system_info(count),
                            ));
                            match res {
                                Ok(()) => {
                                    let _ = evt_tx.send(WorkerEvent::TaskFinished {
                                        ok: true,
                                        message: vexel_i18n::tf(
                                            "store.status.remove_ok",
                                            &[("pkg", &attr)],
                                        ),
                                    });
                                }
                                Err(err) => {
                                    let _ = evt_tx.send(WorkerEvent::TaskFinished {
                                        ok: false,
                                        message: vexel_i18n::tf(
                                            "store.status.action_err",
                                            &[("error", &err)],
                                        ),
                                    });
                                }
                            }
                        }
                        WorkerCmd::RunOnce(attr) => {
                            let label = vexel_i18n::tf("store.status.running", &[("pkg", &attr)]);
                            let _ = evt_tx.send(WorkerEvent::TaskStarted(label));
                            let flake_ref = format!("nixpkgs#{attr}");
                            match spawn_nix_run(&flake_ref) {
                                Ok(()) => {
                                    let _ = evt_tx.send(WorkerEvent::TaskFinished {
                                        ok: true,
                                        message: vexel_i18n::tf(
                                            "store.status.run_started",
                                            &[("pkg", &attr)],
                                        ),
                                    });
                                }
                                Err(err) => {
                                    let _ = evt_tx.send(WorkerEvent::TaskFinished {
                                        ok: false,
                                        message: vexel_i18n::tf(
                                            "store.status.action_err",
                                            &[("error", &err)],
                                        ),
                                    });
                                }
                            }
                        }
                        WorkerCmd::UpgradeAll => {
                            let _ = evt_tx.send(WorkerEvent::TaskStarted(vexel_i18n::t(
                                "store.status.upgrading",
                            )));
                            let res = run_nix_streaming(&["profile", "upgrade", "--all"], &evt_tx);
                            let list = query_profile_list();
                            let count = list.len();
                            let _ = evt_tx.send(WorkerEvent::InstalledLoaded(list));
                            let _ = evt_tx.send(WorkerEvent::SystemInfoLoaded(
                                query_nix_system_info(count),
                            ));
                            match res {
                                Ok(()) => {
                                    let _ = evt_tx.send(WorkerEvent::TaskFinished {
                                        ok: true,
                                        message: vexel_i18n::t("store.status.upgrade_ok"),
                                    });
                                }
                                Err(err) => {
                                    let _ = evt_tx.send(WorkerEvent::TaskFinished {
                                        ok: false,
                                        message: vexel_i18n::tf(
                                            "store.status.action_err",
                                            &[("error", &err)],
                                        ),
                                    });
                                }
                            }
                        }
                        WorkerCmd::GarbageCollect => {
                            let _ = evt_tx.send(WorkerEvent::TaskStarted(vexel_i18n::t(
                                "store.status.gc_running",
                            )));
                            let res = run_nix_streaming(&["store", "gc"], &evt_tx);
                            let list = query_profile_list();
                            let _ = evt_tx.send(WorkerEvent::SystemInfoLoaded(
                                query_nix_system_info(list.len()),
                            ));
                            match res {
                                Ok(()) => {
                                    let _ = evt_tx.send(WorkerEvent::TaskFinished {
                                        ok: true,
                                        message: vexel_i18n::t("store.status.gc_ok"),
                                    });
                                }
                                Err(err) => {
                                    let _ = evt_tx.send(WorkerEvent::TaskFinished {
                                        ok: false,
                                        message: vexel_i18n::tf(
                                            "store.status.action_err",
                                            &[("error", &err)],
                                        ),
                                    });
                                }
                            }
                        }
                    }
                }
            });

        Self { cmd_tx, evt_rx }
    }

    pub fn send(&self, cmd: WorkerCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn drain_events(&self) -> Vec<WorkerEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.evt_rx.try_recv() {
            out.push(ev);
        }
        out
    }
}

pub fn find_nix_binary() -> Option<String> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in path_var.split(':') {
            let cand = Path::new(dir).join("nix");
            if cand.is_file() {
                return Some(cand.to_string_lossy().into_owned());
            }
        }
    }
    for fallback in [
        "/run/current-system/sw/bin/nix",
        "/nix/var/nix/profiles/default/bin/nix",
    ] {
        if Path::new(fallback).is_file() {
            return Some(fallback.to_string());
        }
    }
    None
}

fn nix_base_cmd() -> Result<Command, String> {
    let bin = find_nix_binary().ok_or_else(|| vexel_i18n::t("store.err.no_nix"))?;
    let mut cmd = Command::new(bin);
    cmd.args(["--extra-experimental-features", "nix-command flakes"]);
    Ok(cmd)
}

fn run_nix_streaming(args: &[&str], evt_tx: &Sender<WorkerEvent>) -> Result<(), String> {
    let mut cmd = nix_base_cmd()?;
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let mut last_err_line = String::new();

    if let Some(stderr) = child.stderr.take() {
        let reader = BufReader::new(stderr);
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                last_err_line = trimmed.to_string();
                let _ = evt_tx.send(WorkerEvent::TaskLog(trimmed.to_string()));
            }
        }
    }

    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else if !last_err_line.is_empty() {
        Err(last_err_line)
    } else {
        Err(format!("exit code {:?}", status.code()))
    }
}

fn run_nix_profile_add(attr: &str, evt_tx: &Sender<WorkerEvent>) -> Result<(), String> {
    let flake_ref = format!("nixpkgs#{attr}");
    match run_nix_streaming(&["profile", "add", &flake_ref], evt_tx) {
        Ok(()) => Ok(()),
        Err(err) if err.contains("not a recognised flag") || err.contains("is not a valid") || err.contains("unknown") => {
            run_nix_streaming(&["profile", "install", &flake_ref], evt_tx)
        }
        Err(err) => Err(err),
    }
}

fn spawn_nix_run(flake_ref: &str) -> Result<(), String> {
    let mut cmd = nix_base_cmd()?;
    cmd.args(["run", flake_ref])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn copy_to_clipboard(text: &str) -> bool {
    // 1. Prefer VEXEL compositor IPC clipboard (works seamlessly without external tools)
    let sock = default_socket_path();
    if let Ok(mut stream) = UnixStream::connect(&sock) {
        let req = IpcRequest::new(
            1,
            IpcMethod::SetClipboard {
                text: Some(text.to_string()),
                png_path: None,
            },
        );
        if let Ok(payload) = serde_json::to_string(&req) {
            if writeln!(stream, "{payload}").is_ok() && stream.flush().is_ok() {
                return true;
            }
        }
    }

    // 2. Fallback to wl-copy
    if let Ok(mut child) = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        return true;
    }
    false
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
    let hay = format!("{} {}", attr.to_ascii_lowercase(), desc.to_ascii_lowercase());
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
    let val: Value = serde_json::from_str(raw).map_err(|e| format!("invalid nix search JSON: {e}"))?;
    let Some(obj) = val.as_object() else {
        return Ok(Vec::new());
    };
    let q_low = query.to_ascii_lowercase();
    let mut scored: Vec<(i32, PackageEntry)> = Vec::new();

    for (key, meta) in obj {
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

fn search_nixpkgs(query: &str) -> Result<Vec<PackageEntry>, String> {
    if query.trim().is_empty() {
        return Ok(curated_catalog());
    }
    let mut cmd = nix_base_cmd()?;
    let out = cmd
        .args(["search", "nixpkgs", query, "--json"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "nix search failed".to_string()
        } else {
            stderr
        });
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_nix_search_json(&stdout, query)
}

/// Parses `nix profile list --json` in both modern Nix (object map `elements`) and legacy Nix (array `elements`).
pub fn parse_nix_profile_list_json(raw: &str) -> Vec<InstalledProfilePkg> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let Some(elements) = val.get("elements") else {
        return out;
    };

    let extract_item = |key: String, item: &Value| -> InstalledProfilePkg {
        let attr_raw = item
            .get("attrPath")
            .and_then(Value::as_str)
            .unwrap_or(&key);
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
            out.push(extract_item(k.clone(), item));
        }
    } else if let Some(arr) = elements.as_array() {
        for (idx, item) in arr.iter().enumerate() {
            out.push(extract_item(idx.to_string(), item));
        }
    }

    out.sort_by_key(|a| a.attr.to_ascii_lowercase());
    out
}

fn query_profile_list() -> Vec<InstalledProfilePkg> {
    let Ok(mut cmd) = nix_base_cmd() else {
        return Vec::new();
    };
    let Ok(out) = cmd.args(["profile", "list", "--json"]).output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_nix_profile_list_json(&String::from_utf8_lossy(&out.stdout))
}

fn query_nix_system_info(profile_pkg_count: usize) -> NixSystemInfo {
    let mut info = NixSystemInfo {
        profile_pkg_count,
        is_nixos: Path::new("/etc/NIXOS").exists(),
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

    // Count NixOS system generations cleanly from /nix/var/nix/profiles
    if let Ok(entries) = fs::read_dir("/nix/var/nix/profiles") {
        let mut gens: Vec<u32> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(rest) = name.strip_prefix("system-") {
                if let Some(num_str) = rest.strip_suffix("-link") {
                    if let Ok(n) = num_str.parse::<u32>() {
                        gens.push(n);
                    }
                }
            }
        }
        gens.sort_unstable();
        info.generation_count = gens.len();
        if let Some(last) = gens.last() {
            info.current_generation = format!("#{last}");
        }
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

pub fn apply_install_state(
    entries: &mut [PackageEntry],
    installed: &[InstalledProfilePkg],
    sys_bins: &HashSet<String>,
) {
    let mut by_attr: HashMap<String, String> = HashMap::new();
    for p in installed {
        by_attr.insert(p.attr.to_ascii_lowercase(), p.element_key.clone());
    }
    for e in entries {
        let key = e.attr.to_ascii_lowercase();
        e.profile_element = by_attr.get(&key).cloned();
        e.in_system = sys_bins.contains(&key);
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
        ("firefox", "Firefox", "Fast, privacy-respecting open-source web browser", Category::Internet),
        ("chromium", "Chromium", "Open-source web browser project behind Chrome", Category::Internet),
        ("thunderbird", "Thunderbird", "Full-featured email, calendar and RSS client", Category::Internet),
        ("vesktop", "Vesktop", "Wayland-friendly Discord client with Vencord", Category::Internet),
        ("telegram-desktop", "Telegram Desktop", "Fast cross-platform messaging client", Category::Internet),
        ("signal-desktop", "Signal Desktop", "End-to-end encrypted private messenger", Category::Internet),
        // Development
        ("vscode", "Visual Studio Code", "Extensible code editor with Wayland support", Category::Development),
        ("zed-editor", "Zed", "High-performance GPU-accelerated Rust code editor", Category::Development),
        ("neovim", "Neovim", "Hyperextensible Vim-based text editor", Category::Development),
        ("helix", "Helix", "Post-modern modal text editor written in Rust", Category::Development),
        ("lazygit", "Lazygit", "Simple terminal UI for Git workflows", Category::Development),
        ("gh", "GitHub CLI", "Official GitHub command-line tool", Category::Development),
        ("go", "Go", "Statically typed compiled systems & cloud language", Category::Development),
        ("nodejs", "Node.js", "JavaScript runtime built on V8", Category::Development),
        ("docker", "Docker", "Container runtime and CLI toolchain", Category::Development),
        // Media & Graphics
        ("mpv", "mpv", "Lightweight hardware-accelerated media player", Category::Media),
        ("vlc", "VLC", "Cross-platform multimedia player & streamer", Category::Media),
        ("gimp", "GIMP", "GNU Image Manipulation Program", Category::Media),
        ("inkscape", "Inkscape", "Vector graphics editor (SVG)", Category::Media),
        ("obs-studio", "OBS Studio", "Screen recording and live streaming studio", Category::Media),
        ("blender", "Blender", "3D creation suite for modeling and animation", Category::Media),
        ("spotify", "Spotify", "Music streaming desktop client", Category::Media),
        // System & CLI Power Tools
        ("btop", "btop", "Modern TUI resource and GPU monitor", Category::System),
        ("ripgrep", "ripgrep", "Blazing-fast recursive regex search tool (rg)", Category::System),
        ("fd", "fd", "Fast and user-friendly alternative to find", Category::System),
        ("fzf", "fzf", "General-purpose command-line fuzzy finder", Category::System),
        ("bat", "bat", "Cat clone with syntax highlighting and Git integration", Category::System),
        ("eza", "eza", "Modern replacement for ls with icons and Git status", Category::System),
        ("nh", "nh (Nix Helper)", "Clean CLI wrapper for nixos-rebuild & garbage collection", Category::System),
        ("tailscale", "Tailscale", "Zero-config WireGuard mesh VPN", Category::System),
        ("keepassxc", "KeePassXC", "Offline cross-platform password manager", Category::System),
        // Office & Productivity
        ("libreoffice-fresh", "LibreOffice", "Complete open-source office suite", Category::Office),
        ("obsidian", "Obsidian", "Local-first Markdown knowledge base and notes", Category::Office),
        ("zathura", "Zathura", "Minimal keyboard-driven PDF & document viewer", Category::Office),
        ("nextcloud-client", "Nextcloud Client", "Desktop file synchronization for Nextcloud", Category::Office),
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

    #[test]
    fn parses_nix_search_json_and_ranks_exact_match_first() {
        let sample = r#"{
            "legacyPackages.x86_64-linux.haskellPackages.ripgrep-wrapper": {
                "pname": "ripgrep-wrapper",
                "version": "0.1.0",
                "description": "Haskell wrapper"
            },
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
        let pkgs = parse_nix_profile_list_json(modern);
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
        let legacy_pkgs = parse_nix_profile_list_json(legacy);
        assert_eq!(legacy_pkgs.len(), 1);
        assert_eq!(legacy_pkgs[0].element_key, "0");
        assert_eq!(legacy_pkgs[0].attr, "fd");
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
    }
}
