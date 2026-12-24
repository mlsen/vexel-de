use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use vexel_protocol::ipc::default_shell_socket_path;
use vexel_protocol::{UpdatesConfig, VexelConfig};

use crate::backend::{
    find_nix_binary, format_unix_date_ymd, is_running_on_live_iso, nix_nixpkgs_cmd,
    normalize_nixpkgs_attr, tool_command,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputUpdateInfo {
    pub name: String,
    pub repo_url: String,
    pub ref_name: String,
    pub locked_rev: String,
    pub latest_rev: String,
    pub locked_date: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileUpdateInfo {
    pub attr: String,
    pub element_key: String,
    pub repo_url: String,
    pub ref_name: String,
    pub locked_rev: String,
    pub latest_rev: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckReport {
    pub checked_at_unix: i64,
    pub system_updates: Vec<InputUpdateInfo>,
    pub profile_updates: Vec<ProfileUpdateInfo>,
    pub checked_system_inputs: usize,
    pub checked_profile_pkgs: usize,
    #[serde(default)]
    pub last_notified_fingerprint: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

impl UpdateCheckReport {
    pub fn total_updates(&self) -> usize {
        self.system_updates.len() + self.profile_updates.len()
    }

    pub fn has_updates(&self) -> bool {
        self.total_updates() > 0
    }

    pub fn fingerprint(&self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(self.total_updates());
        for u in &self.system_updates {
            parts.push(format!("sys:{}:{}", u.name, short_rev(&u.latest_rev)));
        }
        for u in &self.profile_updates {
            parts.push(format!("prof:{}:{}", u.attr, short_rev(&u.latest_rev)));
        }
        parts.sort();
        parts.join("|")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedFlakeInput {
    pub name: String,
    pub repo_url: String,
    pub ref_name: String,
    pub locked_rev: String,
    pub locked_date: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedProfileSource {
    pub element_key: String,
    pub attr: String,
    pub repo_url: String,
    pub ref_name: String,
    pub locked_rev: String,
}

pub fn short_rev(rev: &str) -> &str {
    match rev.char_indices().nth(8) {
        Some((idx, _)) => &rev[..idx],
        None => rev,
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn update_cache_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        if !xdg.trim().is_empty() {
            return Some(PathBuf::from(xdg).join("vexel-de/update-check.json"));
        }
    }
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(|h| PathBuf::from(h).join(".cache/vexel-de/update-check.json"))
}

pub fn load_cached_report() -> Option<UpdateCheckReport> {
    let path = update_cache_path()?;
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_cached_report(report: &UpdateCheckReport) {
    let Some(path) = update_cache_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(report) {
        let tmp = path.with_extension(format!("{}.json.tmp", std::process::id()));
        if fs::write(&tmp, json).is_ok() && fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    }
}

pub fn clear_cached_updates(clear_system: bool, clear_profile: bool) {
    if let Some(mut rep) = load_cached_report() {
        if clear_system {
            rep.system_updates.clear();
        }
        if clear_profile {
            rep.profile_updates.clear();
        }
        if !rep.has_updates() {
            rep.last_notified_fingerprint = None;
        }
        save_cached_report(&rep);
    }
}

pub fn load_updates_config() -> UpdatesConfig {
    VexelConfig::load_layered().config.updates
}

/// Parses all direct remote Git/GitHub/GitLab root inputs from a `flake.lock` JSON file.
pub fn parse_flake_lock_inputs(raw: &str) -> Vec<LockedFlakeInput> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(nodes) = val.get("nodes").and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(root_inputs) = nodes
        .get("root")
        .and_then(|r| r.get("inputs"))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for (input_name, target_val) in root_inputs {
        let Some(node_key) = target_val.as_str() else {
            // Skip `follows` arrays (they inherit another input's lock)
            continue;
        };
        let Some(node) = nodes.get(node_key) else {
            continue;
        };
        let Some(locked) = node.get("locked").and_then(Value::as_object) else {
            continue;
        };
        let original = node.get("original").and_then(Value::as_object);
        let Some(rev) = locked.get("rev").and_then(Value::as_str) else {
            continue;
        };
        if rev.trim().is_empty() {
            continue;
        }
        let locked_type = locked.get("type").and_then(Value::as_str).unwrap_or("");
        let repo_url = match locked_type {
            "github" => {
                let owner = locked.get("owner").and_then(Value::as_str).unwrap_or("");
                let repo = locked.get("repo").and_then(Value::as_str).unwrap_or("");
                if owner.is_empty() || repo.is_empty() {
                    continue;
                }
                format!("https://github.com/{owner}/{repo}.git")
            }
            "gitlab" => {
                let host = locked
                    .get("host")
                    .and_then(Value::as_str)
                    .unwrap_or("gitlab.com");
                let owner = locked.get("owner").and_then(Value::as_str).unwrap_or("");
                let repo = locked.get("repo").and_then(Value::as_str).unwrap_or("");
                if owner.is_empty() || repo.is_empty() {
                    continue;
                }
                format!("https://{host}/{owner}/{repo}.git")
            }
            "git" => {
                let url = original
                    .and_then(|o| o.get("url"))
                    .or_else(|| locked.get("url"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if url.is_empty() || url.starts_with("file:") || url.starts_with('/') {
                    continue;
                }
                url.to_string()
            }
            _ => continue,
        };

        // If `original.rev` is explicitly pinned to a specific commit, don't flag it as outdated.
        if original
            .and_then(|o| o.get("rev"))
            .and_then(Value::as_str)
            .map(|s| !s.is_empty())
            .unwrap_or(false)
        {
            continue;
        }

        let ref_name = original
            .and_then(|o| o.get("ref"))
            .or_else(|| locked.get("ref"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("HEAD")
            .to_string();

        let locked_date = locked
            .get("lastModified")
            .and_then(Value::as_i64)
            .map(format_unix_date_ymd)
            .unwrap_or_default();

        out.push(LockedFlakeInput {
            name: input_name.clone(),
            repo_url,
            ref_name,
            locked_rev: rev.to_string(),
            locked_date,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn is_hex_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn extract_query_param<'a>(url: &'a str, key: &str) -> Option<&'a str> {
    let (_, query) = url.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key && !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

fn parse_github_or_git_flake_url(
    original_url: &str,
    locked_url: &str,
    default_nixpkgs_ref: Option<&str>,
) -> Option<(String, String, String)> {
    let orig = original_url.trim();
    let locked = locked_url.trim();
    let locked_base = locked.split('?').next().unwrap_or(locked);

    // Extract locked 40-char rev either from `?rev=...` or `github:owner/repo/<rev>`
    let locked_rev = extract_query_param(locked, "rev")
        .filter(|s| is_hex_sha(s))
        .map(ToString::to_string)
        .or_else(|| {
            locked_base
                .strip_prefix("github:")
                .or_else(|| locked_base.strip_prefix("gitlab:"))
                .and_then(|rest| rest.split('/').nth(2))
                .filter(|s| is_hex_sha(s))
                .map(ToString::to_string)
        })?;

    // Resolve upstream repo_url + ref_name
    if orig == "flake:nixpkgs" || orig.starts_with("flake:nixpkgs/") {
        let ref_name = orig
            .strip_prefix("flake:nixpkgs/")
            .filter(|s| !s.is_empty())
            .or(default_nixpkgs_ref)?;
        return Some((
            "https://github.com/NixOS/nixpkgs.git".to_string(),
            ref_name.to_string(),
            locked_rev,
        ));
    }

    let orig_base = orig.split('?').next().unwrap_or(orig);
    if let Some(rest) = orig_base.strip_prefix("github:") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() >= 2 {
            let ref_part = parts.get(2).copied().unwrap_or("");
            if is_hex_sha(ref_part) {
                // Explicitly pinned to a commit hash
                return None;
            }
            let ref_name = extract_query_param(orig, "ref")
                .or_else(|| (!ref_part.is_empty()).then_some(ref_part))
                .unwrap_or("HEAD");
            return Some((
                format!("https://github.com/{}/{}.git", parts[0], parts[1]),
                ref_name.to_string(),
                locked_rev,
            ));
        }
    }

    if let Some(rest) = orig_base.strip_prefix("gitlab:") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() >= 2 {
            let ref_part = parts.get(2).copied().unwrap_or("");
            if is_hex_sha(ref_part) {
                return None;
            }
            let host = extract_query_param(orig, "host").unwrap_or("gitlab.com");
            let ref_name = extract_query_param(orig, "ref")
                .or_else(|| (!ref_part.is_empty()).then_some(ref_part))
                .unwrap_or("HEAD");
            return Some((
                format!("https://{host}/{}/{}.git", parts[0], parts[1]),
                ref_name.to_string(),
                locked_rev,
            ));
        }
    }

    if let Some(git_url) = orig_base.strip_prefix("git+") {
        if git_url.starts_with("http://") || git_url.starts_with("https://") {
            let ref_name = extract_query_param(orig, "ref").unwrap_or("HEAD");
            return Some((git_url.to_string(), ref_name.to_string(), locked_rev));
        }
    }

    // Fallback: derive repo from locked github URL if original was indirect (e.g. `flake:foo`)
    if let Some(rest) = locked_base.strip_prefix("github:") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() >= 2 {
            let ref_name = if parts[0].eq_ignore_ascii_case("nixos")
                && parts[1].eq_ignore_ascii_case("nixpkgs")
            {
                default_nixpkgs_ref?
            } else {
                "HEAD"
            };
            return Some((
                format!("https://github.com/{}/{}.git", parts[0], parts[1]),
                ref_name.to_string(),
                locked_rev,
            ));
        }
    }

    None
}

/// The nixpkgs branch when the flake registry has nothing to say about it: what the global
/// registry of Nix points to.
const DEFAULT_NIXPKGS_BRANCH: &str = "nixpkgs-unstable";

/// The branch of github:NixOS/nixpkgs that a plain `nixpkgs` stands for on this machine,
/// from the output of `nix registry list` (the first entry counts, as for Nix). `None` when
/// the registry pins it to a revision or takes it from somewhere else, say a store path:
/// then there is no branch that installed packages could be behind of.
fn registry_nixpkgs_branch(listing: &str) -> Option<String> {
    let target = listing.lines().find_map(|line| {
        let mut parts = line.split_whitespace().skip(1);
        (parts.next() == Some("flake:nixpkgs"))
            .then(|| parts.next())
            .flatten()
    });
    let Some(target) = target else {
        return Some(DEFAULT_NIXPKGS_BRANCH.to_string());
    };
    if extract_query_param(target, "rev").is_some() {
        return None;
    }
    let path = target.strip_prefix("github:")?.split('?').next()?;
    let mut parts = path.splitn(3, '/');
    let is_nixpkgs = parts.next()?.eq_ignore_ascii_case("nixos")
        && parts.next()?.eq_ignore_ascii_case("nixpkgs");
    let branch = extract_query_param(target, "ref")
        .or(parts.next())
        .unwrap_or("HEAD");
    (is_nixpkgs && !is_hex_sha(branch)).then(|| branch.to_string())
}

fn query_registry_nixpkgs_branch() -> Option<String> {
    // Without the global registry where a local one decides: when that cannot be fetched,
    // Nix would list nothing at all, and a pinned nixpkgs would look like a branch.
    let listing = nix_nixpkgs_cmd().ok().and_then(|mut cmd| {
        cmd.args(["registry", "list"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
    });
    let listing = listing.map(|out| out.stdout).unwrap_or_default();
    registry_nixpkgs_branch(&String::from_utf8_lossy(&listing))
}

/// Parses `nix profile list --json` output into checkable upstream flake sources.
/// `default_nixpkgs_ref` is the branch a plain `nixpkgs` stands for, if any.
pub fn parse_profile_sources_json(
    raw: &str,
    default_nixpkgs_ref: Option<&str>,
) -> Vec<LockedProfileSource> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(elements) = val.get("elements") else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut handle_item = |key: String, item: &Value| {
        if !item.get("active").and_then(Value::as_bool).unwrap_or(true) {
            return;
        }
        let orig_url = item
            .get("originalUrl")
            .and_then(Value::as_str)
            .unwrap_or("");
        let locked_url = item.get("url").and_then(Value::as_str).unwrap_or("");
        if orig_url.is_empty() && locked_url.is_empty() {
            return;
        }
        let Some((repo_url, ref_name, locked_rev)) =
            parse_github_or_git_flake_url(orig_url, locked_url, default_nixpkgs_ref)
        else {
            return;
        };
        let attr_raw = item.get("attrPath").and_then(Value::as_str).unwrap_or(&key);
        let attr = normalize_nixpkgs_attr(attr_raw);
        out.push(LockedProfileSource {
            element_key: key,
            attr,
            repo_url,
            ref_name,
            locked_rev,
        });
    };

    if let Some(map) = elements.as_object() {
        for (k, item) in map {
            handle_item(k.clone(), item);
        }
    } else if let Some(arr) = elements.as_array() {
        for (idx, item) in arr.iter().enumerate() {
            handle_item(idx.to_string(), item);
        }
    }
    out.sort_by_key(|a| a.attr.to_ascii_lowercase());
    out
}

/// Parses `git ls-remote` output and extracts the 40-char commit SHA.
/// Supports branches (`refs/heads/<ref>`), lightweight tags (`refs/tags/<ref>`),
/// and annotated tags (preferring the peeled commit `refs/tags/<ref>^{}`).
pub fn parse_git_ls_remote_sha(stdout: &str, wanted_ref: &str) -> Option<String> {
    let mut first_sha: Option<String> = None;
    let mut tag_sha: Option<String> = None;
    let exact_head = format!("refs/heads/{wanted_ref}");
    let exact_tag = format!("refs/tags/{wanted_ref}");
    let peeled_tag = format!("refs/tags/{wanted_ref}^{{}}");
    for line in stdout.lines() {
        let mut parts = line.split_whitespace();
        let Some(sha) = parts.next() else {
            continue;
        };
        if !is_hex_sha(sha) {
            continue;
        }
        let r = parts.next().unwrap_or("");
        if first_sha.is_none() {
            first_sha = Some(sha.to_string());
        }
        if r == wanted_ref || r == exact_head || r == peeled_tag {
            return Some(sha.to_string());
        }
        if r == exact_tag {
            tag_sha = Some(sha.to_string());
        }
    }
    tag_sha.or(first_sha)
}

fn resolve_remote_head(
    repo_url: &str,
    ref_name: &str,
    cache: &mut HashMap<(String, String), Option<String>>,
) -> Option<String> {
    let key = (repo_url.to_string(), ref_name.to_string());
    if let Some(cached) = cache.get(&key) {
        return cached.clone();
    }

    let query_refs: Vec<String> = if ref_name.is_empty() || ref_name == "HEAD" {
        vec!["HEAD".to_string()]
    } else if ref_name.starts_with("refs/") {
        vec![ref_name.to_string()]
    } else {
        vec![
            format!("refs/heads/{ref_name}"),
            format!("refs/tags/{ref_name}"),
            format!("refs/tags/{ref_name}^{{}}"),
        ]
    };

    // Fast, zero-rate-limit upstream check via `git ls-remote` with low-speed timeout
    let mut git_cmd = tool_command("git");
    git_cmd.env("GIT_TERMINAL_PROMPT", "0").args([
        "-c",
        "http.lowSpeedLimit=1000",
        "-c",
        "http.lowSpeedTime=10",
        "ls-remote",
        "--",
        repo_url,
    ]);
    for r in &query_refs {
        git_cmd.arg(r);
    }
    let mut resolved = git_cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_git_ls_remote_sha(&String::from_utf8_lossy(&o.stdout), ref_name));

    // Fallback for GitHub repos via `curl` when `git` is unavailable
    if resolved.is_none() {
        if let Some(slug) = repo_url
            .strip_prefix("https://github.com/")
            .map(|s| s.trim_end_matches(".git"))
        {
            let target_ref = if ref_name.is_empty() {
                "HEAD"
            } else {
                ref_name
            };
            let api_url = format!("https://api.github.com/repos/{slug}/commits/{target_ref}");
            resolved = tool_command("curl")
                .args([
                    "-fsSL",
                    "--max-time",
                    "8",
                    "-H",
                    "Accept: application/vnd.github.sha",
                    "-H",
                    "User-Agent: vexel-store-update-check",
                    &api_url,
                ])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| is_hex_sha(s));
        }
    }

    cache.insert(key, resolved.clone());
    resolved
}

fn query_nix_profile_json() -> Option<String> {
    let out = Command::new(find_nix_binary()?)
        .args([
            "--extra-experimental-features",
            "nix-command flakes",
            "profile",
            "list",
            "--json",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Runs a full update check for NixOS system flake inputs and user `nix profile` packages.
/// Respects `UpdatesConfig` (enabled, interval_hours, check_system, check_profile) unless `force` is true.
pub fn run_update_check(force: bool) -> UpdateCheckReport {
    let cfg = load_updates_config();
    let prev = load_cached_report();

    if !force {
        if !cfg.enabled {
            return prev.unwrap_or_default();
        }
        if let Some(ref cached) = prev {
            let min_age = (cfg.interval_hours.max(1) as i64) * 3600;
            // A check that failed, even in part, is not worth waiting for.
            if cached.error.is_none() && now_unix().saturating_sub(cached.checked_at_unix) < min_age
            {
                return cached.clone();
            }
        }
    }

    // 1. NixOS System Flake Inputs (`/etc/nixos/flake.lock` or `$VEXEL_NIXOS_FLAKE/flake.lock`)
    let mut inputs = Vec::new();
    let env_flake = std::env::var("VEXEL_NIXOS_FLAKE")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let skip_live = is_running_on_live_iso() && env_flake.is_none();
    if cfg.check_system && !skip_live {
        let flake_dir = env_flake.unwrap_or_else(|| "/etc/nixos".to_string());
        let lock_path = Path::new(&flake_dir).join("flake.lock");
        if let Ok(raw) = fs::read_to_string(&lock_path) {
            inputs = parse_flake_lock_inputs(&raw);
        }
    }

    // 2. User `nix profile` Packages
    let mut sources = Vec::new();
    if cfg.check_profile {
        if let Some(raw_profile) = query_nix_profile_json() {
            let branch = query_registry_nixpkgs_branch();
            sources = parse_profile_sources_json(&raw_profile, branch.as_deref());
        }
    }

    let mut remote_cache: HashMap<(String, String), Option<String>> = HashMap::new();
    let report = compare_with_upstream(inputs, sources, prev, now_unix(), |repo, branch| {
        resolve_remote_head(repo, branch, &mut remote_cache)
    });
    save_cached_report(&report);
    report
}

/// `https://github.com/NixOS/nixpkgs.git` -> `NixOS/nixpkgs`.
fn repo_label(repo_url: &str) -> &str {
    repo_url
        .trim_start_matches("https://")
        .trim_start_matches("github.com/")
        .trim_end_matches(".git")
}

/// Compares what is locked with the newest revisions `resolve` finds. A source that cannot
/// be reached keeps the update the previous report knew about, and is named in `error`.
fn compare_with_upstream(
    inputs: Vec<LockedFlakeInput>,
    sources: Vec<LockedProfileSource>,
    prev: Option<UpdateCheckReport>,
    now: i64,
    mut resolve: impl FnMut(&str, &str) -> Option<String>,
) -> UpdateCheckReport {
    let mut report = UpdateCheckReport {
        checked_at_unix: now,
        last_notified_fingerprint: prev
            .as_ref()
            .and_then(|p| p.last_notified_fingerprint.clone()),
        checked_system_inputs: inputs.len(),
        checked_profile_pkgs: sources.len(),
        ..UpdateCheckReport::default()
    };
    let known = prev.clone().unwrap_or_default();
    let attempted = !inputs.is_empty() || !sources.is_empty();
    let mut any_reached = false;
    let mut unreached: Vec<String> = Vec::new();
    let mut note_unreached = |repo_url: &str| {
        let label = repo_label(repo_url).to_string();
        if !unreached.contains(&label) {
            unreached.push(label);
        }
    };

    for inp in inputs {
        let Some(latest) = resolve(&inp.repo_url, &inp.ref_name) else {
            note_unreached(&inp.repo_url);
            // Still true as long as the same revision is locked.
            report.system_updates.extend(
                known
                    .system_updates
                    .iter()
                    .find(|u| {
                        u.name == inp.name
                            && u.repo_url == inp.repo_url
                            && u.ref_name == inp.ref_name
                            && u.locked_rev == inp.locked_rev
                    })
                    .cloned(),
            );
            continue;
        };
        any_reached = true;
        if !latest.eq_ignore_ascii_case(&inp.locked_rev) {
            report.system_updates.push(InputUpdateInfo {
                name: inp.name,
                repo_url: inp.repo_url,
                ref_name: inp.ref_name,
                locked_rev: inp.locked_rev,
                latest_rev: latest,
                locked_date: inp.locked_date,
            });
        }
    }

    for src in sources {
        let Some(latest) = resolve(&src.repo_url, &src.ref_name) else {
            note_unreached(&src.repo_url);
            report.profile_updates.extend(
                known
                    .profile_updates
                    .iter()
                    .find(|u| {
                        u.element_key == src.element_key
                            && u.repo_url == src.repo_url
                            && u.ref_name == src.ref_name
                            && u.locked_rev == src.locked_rev
                    })
                    .cloned(),
            );
            continue;
        };
        any_reached = true;
        if !latest.eq_ignore_ascii_case(&src.locked_rev) {
            report.profile_updates.push(ProfileUpdateInfo {
                attr: src.attr,
                element_key: src.element_key,
                repo_url: src.repo_url,
                ref_name: src.ref_name,
                locked_rev: src.locked_rev,
                latest_rev: latest,
            });
        }
    }

    if attempted && !any_reached {
        return unreachable_report(prev, vexel_i18n::t("store.updates.offline"));
    }
    if !unreached.is_empty() {
        report.error = Some(vexel_i18n::tf(
            "store.updates.partly",
            &[("sources", &unreached.join(", "))],
        ));
    }
    report
}

/// The report for a check that reached no upstream at all (offline). It keeps what the last
/// successful check found, including its time: a failed check must neither hide updates that
/// are already known nor count as "checked", or the timer would wait a whole interval
/// before trying again.
fn unreachable_report(prev: Option<UpdateCheckReport>, error: String) -> UpdateCheckReport {
    UpdateCheckReport {
        error: Some(error),
        ..prev.unwrap_or_default()
    }
}

/// Dispatches an actionable desktop notification when pending updates exist.
/// Deduplicates by update fingerprint unless `force` is true.
pub fn notify_if_updates(report: &mut UpdateCheckReport, force: bool) -> bool {
    if !report.has_updates() {
        return false;
    }
    let fp = report.fingerprint();
    if !force && report.last_notified_fingerprint.as_deref() == Some(fp.as_str()) {
        return false;
    }

    let sys_n = report.system_updates.len();
    let prof_n = report.profile_updates.len();
    let (title, body, target_tab) = match (sys_n > 0, prof_n > 0) {
        (true, true) => {
            let names: Vec<&str> = report
                .system_updates
                .iter()
                .take(3)
                .map(|u| u.name.as_str())
                .collect();
            (
                vexel_i18n::t("store.updates.notify_both_title"),
                vexel_i18n::tf(
                    "store.updates.notify_both_body",
                    &[
                        ("sys", &sys_n.to_string()),
                        ("inputs", &names.join(", ")),
                        ("apps", &prof_n.to_string()),
                    ],
                ),
                "system",
            )
        }
        (true, false) => {
            let names: Vec<&str> = report
                .system_updates
                .iter()
                .take(4)
                .map(|u| u.name.as_str())
                .collect();
            (
                vexel_i18n::t("store.updates.notify_sys_title"),
                vexel_i18n::tf(
                    "store.updates.notify_sys_body",
                    &[("count", &sys_n.to_string()), ("inputs", &names.join(", "))],
                ),
                "system",
            )
        }
        (false, true) => (
            vexel_i18n::t("store.updates.notify_apps_title"),
            vexel_i18n::tf(
                "store.updates.notify_apps_body",
                &[("count", &prof_n.to_string())],
            ),
            "installed",
        ),
        (false, false) => return false,
    };

    let action_label = vexel_i18n::t("store.updates.open_store");
    let action_cmd = format!("vexel-store --tab {target_tab}");
    let app_name = vexel_i18n::t("store.window_title");

    let sent = send_shell_action_notification(&app_name, &title, &body, &action_label, &action_cmd)
        || send_notify_send_fallback(&app_name, &title, &body);

    if sent {
        report.last_notified_fingerprint = Some(fp);
        save_cached_report(report);
    }
    sent
}

fn sanitize_tab(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ").trim().to_string()
}

fn send_shell_action_notification(
    app_name: &str,
    title: &str,
    body: &str,
    action_label: &str,
    action_cmd: &str,
) -> bool {
    let sock = default_shell_socket_path();
    let Ok(mut stream) = UnixStream::connect(sock) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
    let line = format!(
        "notify_action {}\t{}\t{}\t{}\t{}\n",
        sanitize_tab(app_name),
        sanitize_tab(title),
        sanitize_tab(body),
        sanitize_tab(action_label),
        sanitize_tab(action_cmd),
    );
    stream.write_all(line.as_bytes()).is_ok() && stream.flush().is_ok()
}

fn send_notify_send_fallback(app_name: &str, title: &str, body: &str) -> bool {
    tool_command("notify-send")
        .args(["-a", app_name, title, body])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flake_lock_direct_inputs_and_skips_follows_and_paths() {
        let sample = r#"{
          "nodes": {
            "nixpkgs": {
              "locked": {
                "lastModified": 1733900000,
                "owner": "NixOS",
                "repo": "nixpkgs",
                "rev": "1111111111111111111111111111111111111111",
                "type": "github"
              },
              "original": {
                "owner": "NixOS",
                "ref": "nixos-unstable",
                "repo": "nixpkgs",
                "type": "github"
              }
            },
            "vexel-os": {
              "locked": {
                "lastModified": 1733950000,
                "owner": "vexel",
                "repo": "vexel-os",
                "rev": "2222222222222222222222222222222222222222",
                "type": "github"
              },
              "original": {
                "owner": "vexel",
                "repo": "vexel-os",
                "type": "github"
              }
            },
            "local-override": {
              "locked": {
                "path": "/tmp/local",
                "type": "path"
              }
            },
            "root": {
              "inputs": {
                "nixpkgs": "nixpkgs",
                "vexel-os": "vexel-os",
                "local": "local-override",
                "followed": ["vexel-os", "nixpkgs"]
              }
            }
          }
        }"#;

        let inputs = parse_flake_lock_inputs(sample);
        assert_eq!(inputs.len(), 2);
        assert_eq!(inputs[0].name, "nixpkgs");
        assert_eq!(inputs[0].repo_url, "https://github.com/NixOS/nixpkgs.git");
        assert_eq!(inputs[0].ref_name, "nixos-unstable");
        assert_eq!(inputs[1].name, "vexel-os");
        assert_eq!(inputs[1].ref_name, "HEAD");
    }

    #[test]
    fn parses_profile_sources_for_nixpkgs_and_github_flakes() {
        let sample = r#"{
          "elements": {
            "ripgrep": {
              "active": true,
              "attrPath": "legacyPackages.x86_64-linux.ripgrep",
              "originalUrl": "flake:nixpkgs",
              "url": "github:NixOS/nixpkgs/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa?narHash=sha256-xyz"
            },
            "custom": {
              "active": true,
              "attrPath": "packages.x86_64-linux.default",
              "originalUrl": "github:foo/bar/main",
              "url": "github:foo/bar/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            }
          }
        }"#;

        let sources = parse_profile_sources_json(sample, Some("nixos-unstable"));
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].attr, "default");
        assert_eq!(sources[0].repo_url, "https://github.com/foo/bar.git");
        assert_eq!(sources[0].ref_name, "main");
        assert_eq!(sources[1].attr, "ripgrep");
        assert_eq!(sources[1].repo_url, "https://github.com/NixOS/nixpkgs.git");
        assert_eq!(sources[1].ref_name, "nixos-unstable");

        // nixpkgs is pinned here, so there is nothing to compare ripgrep with.
        let sources = parse_profile_sources_json(sample, None);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].attr, "default");
    }

    #[test]
    fn a_source_that_cannot_be_reached_keeps_its_known_update() {
        let input = |name: &str, rev: &str| LockedFlakeInput {
            name: name.into(),
            repo_url: format!("https://github.com/x/{name}.git"),
            ref_name: "main".into(),
            locked_rev: rev.into(),
            locked_date: String::new(),
        };
        let inputs = || vec![input("nixpkgs", "old"), input("vexel-os", "v1")];
        let all = compare_with_upstream(inputs(), vec![], None, 100, |repo, _| {
            Some(
                if repo.contains("nixpkgs") {
                    "new"
                } else {
                    "v1"
                }
                .to_string(),
            )
        });
        assert_eq!(all.system_updates.len(), 1);
        assert_eq!(all.error, None);

        // nixpkgs times out, vexel-os answers.
        let only_vexel = |repo: &str, _: &str| repo.contains("vexel").then(|| "v1".to_string());
        let partly = compare_with_upstream(inputs(), vec![], Some(all.clone()), 200, only_vexel);
        assert_eq!(partly.system_updates, all.system_updates);
        let error = partly
            .error
            .clone()
            .expect("says that something is missing");
        assert!(
            error.contains("x/nixpkgs") && !error.contains("vexel"),
            "{error}"
        );

        // Without a known update it is not "up to date" either.
        let first = compare_with_upstream(inputs(), vec![], None, 200, only_vexel);
        assert!(first.system_updates.is_empty() && first.error.is_some());

        // Updated since: the old entry is no longer true.
        let updated = vec![input("nixpkgs", "new"), input("vexel-os", "v1")];
        let rep = compare_with_upstream(updated, vec![], Some(partly), 300, only_vexel);
        assert!(rep.system_updates.is_empty());
        // Nothing reached at all: the last report stays, with its time.
        let none = compare_with_upstream(inputs(), vec![], Some(all.clone()), 400, |_, _| None);
        assert_eq!(none.checked_at_unix, 100);
        assert_eq!(none.system_updates, all.system_updates);
    }

    #[test]
    fn plain_nixpkgs_means_what_the_registry_says() {
        let branch = |listing: &str| registry_nixpkgs_branch(listing);
        let some = |b: &str| Some(b.to_string());
        // Another distribution, or NixOS with channels: only the global registry.
        let global = "global flake:home-manager github:nix-community/home-manager\n\
                      global flake:nixpkgs github:NixOS/nixpkgs/nixpkgs-unstable\n";
        assert_eq!(branch(global), some("nixpkgs-unstable"));
        // The user's or the system's entry comes first.
        let own = format!("user   flake:nixpkgs github:NixOS/nixpkgs/nixos-26.11\n{global}");
        assert_eq!(branch(&own), some("nixos-26.11"));
        assert_eq!(
            branch("user flake:nixpkgs github:NixOS/nixpkgs?ref=nixos-26.11"),
            some("nixos-26.11")
        );
        assert_eq!(
            branch("user flake:nixpkgs github:NixOS/nixpkgs"),
            some("HEAD")
        );
        // Pinned, or not from GitHub.
        let sha = "a".repeat(40);
        for target in [
            "path:/nix/store/x-source?lastModified=1".to_string(),
            format!("github:NixOS/nixpkgs/{sha}"),
            format!("github:NixOS/nixpkgs?rev={sha}"),
            "github:me/nixpkgs/main".to_string(),
            "https://flakehub.com/f/DeterminateSystems/nixpkgs-weekly/0.1".to_string(),
        ] {
            let listing = format!("system flake:nixpkgs {target}\n{global}");
            assert_eq!(branch(&listing), None, "{target}");
        }
        // Offline without a cached registry.
        assert_eq!(branch(""), some("nixpkgs-unstable"));
    }

    #[test]
    fn failed_check_keeps_known_updates_and_last_check_time() {
        let prev = UpdateCheckReport {
            checked_at_unix: 1_800_000_000,
            system_updates: vec![InputUpdateInfo {
                name: "vexel-os".into(),
                repo_url: "https://github.com/vexel/vexel-os.git".into(),
                ref_name: "stable".into(),
                locked_rev: "1".repeat(40),
                latest_rev: "2".repeat(40),
                locked_date: "2026-12-01".into(),
            }],
            checked_system_inputs: 1,
            last_notified_fingerprint: Some("sys:vexel-os:22222222".into()),
            ..UpdateCheckReport::default()
        };
        let rep = unreachable_report(Some(prev.clone()), "offline".into());
        assert_eq!(rep.error.as_deref(), Some("offline"));
        assert_eq!(rep.system_updates, prev.system_updates);
        // Still the time of the last check that worked, so the next timer run tries again.
        assert_eq!(rep.checked_at_unix, prev.checked_at_unix);
        assert_eq!(
            rep.last_notified_fingerprint,
            prev.last_notified_fingerprint
        );

        // Never checked before: stays "never checked" (time 0) instead of "up to date".
        let first = unreachable_report(None, "offline".into());
        assert_eq!(first.checked_at_unix, 0);
        assert!(!first.has_updates());
        assert!(first.error.is_some());
    }

    #[test]
    fn parses_git_ls_remote_output() {
        let out = "abcdef0123456789abcdef0123456789abcdef01\trefs/heads/nixos-unstable\n";
        assert_eq!(
            parse_git_ls_remote_sha(out, "nixos-unstable").as_deref(),
            Some("abcdef0123456789abcdef0123456789abcdef01")
        );

        let annotated_tag = "\
1111111111111111111111111111111111111111\trefs/tags/v1.2.3
2222222222222222222222222222222222222222\trefs/tags/v1.2.3^{}
";
        assert_eq!(
            parse_git_ls_remote_sha(annotated_tag, "v1.2.3").as_deref(),
            Some("2222222222222222222222222222222222222222")
        );
    }

    #[test]
    fn short_rev_handles_ascii_and_utf8_safely() {
        assert_eq!(short_rev("abcdef0123456789"), "abcdef01");
        assert_eq!(short_rev("short"), "short");
        assert_eq!(short_rev("äöüß€£¥©®™"), "äöüß€£¥©");
    }
}
