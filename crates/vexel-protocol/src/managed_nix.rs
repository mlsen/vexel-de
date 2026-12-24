use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Stdio;

use serde::{Deserialize, Serialize};

pub const VEXEL_MANAGED_NIX_PATH: &str = "/etc/nixos/vexel-managed.nix";
const STATE_COMMENT_PREFIX: &str = "# vexel-managed-state: ";

/// A system service that VEXEL Settings can switch on or off in `vexel-managed.nix`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManagedService {
    /// Key in the state comment and in [`VexelManagedConfig::services`].
    pub id: &'static str,
    /// NixOS option set to `true`/`false`.
    pub nix_option: &'static str,
    /// systemd unit the option installs: tells whether the running system has it on.
    pub unit: &'static str,
}

/// Services offered on the System page. Only these ids are ever written, so the state
/// comment can't smuggle arbitrary Nix into the file.
pub const MANAGED_SERVICES: &[ManagedService] = &[
    ManagedService {
        id: "ssh",
        nix_option: "services.openssh.enable",
        unit: "sshd.service",
    },
    ManagedService {
        id: "printing",
        nix_option: "services.printing.enable",
        unit: "cups.service",
    },
    ManagedService {
        id: "tailscale",
        nix_option: "services.tailscale.enable",
        unit: "tailscaled.service",
    },
    ManagedService {
        id: "fwupd",
        nix_option: "services.fwupd.enable",
        unit: "fwupd.service",
    },
];

pub fn managed_service(id: &str) -> Option<&'static ManagedService> {
    MANAGED_SERVICES.iter().find(|s| s.id == id)
}

/// Whether the running system has `svc` enabled: NixOS links every unit it installs into
/// `/etc/systemd/system`.
pub fn managed_service_active_in_system(svc: &ManagedService) -> bool {
    Path::new("/etc/systemd/system").join(svc.unit).exists()
}

/// Kernel series selectable on the System page: `(id, nixpkgs kernel package set)`.
/// No entry in `vexel-managed.nix` means the NixOS default (`linuxPackages`, the current
/// LTS series).
pub const MANAGED_KERNELS: &[(&str, &str)] = &[
    ("latest", "linuxPackages_latest"),
    ("zen", "linuxPackages_zen"),
];

pub fn validate_managed_kernel(id: &str) -> Result<&'static str, String> {
    MANAGED_KERNELS
        .iter()
        .find(|(k, _)| *k == id.trim())
        .map(|(_, attr)| *attr)
        .ok_or_else(|| format!("Unsupported kernel series: '{id}'"))
}

const ALLOWED_THEMES: &[&str] = &[
    "catppuccin-frappe",
    "catppuccin-macchiato",
    "catppuccin-mocha",
    "catppuccin-latte",
];

/// Declarative VEXEL OS overrides managed safely in `/etc/nixos/vexel-managed.nix`
/// by `vexel-settings` and `vexel-store`, without ever touching `/etc/nixos/configuration.nix`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VexelManagedConfig {
    /// Syncs greeter & Plymouth theme (`vexelOs.theme`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_dev: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_gaming: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flatpak: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshots: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tpm2: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secure_boot: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hibernation: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_recording: Option<bool>,
    /// Declarative system packages installed via `vexel-store` (`environment.systemPackages`)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_unfree: Option<bool>,
    /// Kernel series id from [`MANAGED_KERNELS`] (`boot.kernelPackages`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
    /// Service id from [`MANAGED_SERVICES`] → enabled.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<String, bool>,
}

pub fn validate_managed_pkg_attr(attr: &str) -> Result<(), String> {
    let s = attr.trim();
    if s.is_empty()
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!("Invalid nixpkgs attribute name: '{s}'"));
    }
    Ok(())
}

pub fn validate_managed_theme(theme: &str) -> Result<(), String> {
    if ALLOWED_THEMES.contains(&theme.trim()) {
        Ok(())
    } else {
        Err(format!("Unsupported VEXEL OS theme ID: '{theme}'"))
    }
}

/// Returns true when running on a VEXEL OS NixOS flake install with `/etc/nixos/vexel-managed.nix`.
pub fn is_vexel_os_managed_available() -> bool {
    Path::new("/etc/nixos/flake.nix").is_file() && Path::new(VEXEL_MANAGED_NIX_PATH).is_file()
}

impl VexelManagedConfig {
    pub fn load_default() -> Self {
        Self::load_from_path(Path::new(VEXEL_MANAGED_NIX_PATH)).unwrap_or_default()
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let content = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse_nix(&content)
    }

    /// Parse a `vexel-managed.nix` file (reads structured state comment when present, otherwise
    /// parses hand-edited Nix attribute lines best-effort).
    pub fn parse_nix(content: &str) -> Result<Self, String> {
        for line in content.lines() {
            if let Some(json_str) = line.trim().strip_prefix(STATE_COMMENT_PREFIX) {
                if let Ok(mut parsed) = serde_json::from_str::<Self>(json_str) {
                    parsed.normalize();
                    return Ok(parsed);
                }
            }
        }
        // Fallback parser for hand-edited or legacy empty vexel-managed.nix
        let mut cfg = Self::default();
        let mut in_pkgs = false;
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            if line.starts_with("environment.systemPackages") && line.contains('[') {
                in_pkgs = true;
                continue;
            }
            if in_pkgs {
                if line.starts_with("];") || line == "]" {
                    in_pkgs = false;
                } else if validate_managed_pkg_attr(line).is_ok() {
                    cfg.packages.push(line.to_string());
                }
                continue;
            }
            let parse_bool = |s: &str| -> Option<bool> {
                if s.contains("true;") {
                    Some(true)
                } else if s.contains("false;") {
                    Some(false)
                } else {
                    None
                }
            };
            if line.starts_with("theme =") {
                if let Some(start) = line.find('"') {
                    let rest = &line[start + 1..];
                    if let Some(end) = rest.find('"') {
                        let th = &rest[..end];
                        if validate_managed_theme(th).is_ok() {
                            cfg.theme = Some(th.to_string());
                        }
                    }
                }
            } else if line.starts_with("profiles.dev.enable") {
                cfg.profile_dev = parse_bool(line);
            } else if line.starts_with("profiles.gaming.enable") {
                cfg.profile_gaming = parse_bool(line);
            } else if line.starts_with("profiles.desktop.flatpak") {
                cfg.flatpak = parse_bool(line);
            } else if line.starts_with("snapshots.enable") {
                cfg.snapshots = parse_bool(line);
            } else if line.starts_with("security.tpm2.enable") {
                cfg.tpm2 = parse_bool(line);
            } else if line.starts_with("security.secureBoot.enable") {
                cfg.secure_boot = parse_bool(line);
            } else if line.starts_with("hibernation.enable") {
                cfg.hibernation = parse_bool(line);
            } else if line.starts_with("hardware.fingerprint") {
                cfg.fingerprint = parse_bool(line);
            } else if line.starts_with("enableOcr") {
                cfg.ocr = parse_bool(line);
            } else if line.starts_with("enableScreenRecording") {
                cfg.screen_recording = parse_bool(line);
            } else if line.starts_with("nixpkgs.config.allowUnfree") {
                cfg.allow_unfree = parse_bool(line);
            } else if line.starts_with("boot.kernelPackages") {
                cfg.kernel = MANAGED_KERNELS
                    .iter()
                    .find(|(_, attr)| {
                        line.trim_end_matches(';')
                            .rsplit("pkgs.")
                            .next()
                            .is_some_and(|a| a.trim() == *attr)
                    })
                    .map(|(id, _)| id.to_string());
            } else if let Some(svc) = MANAGED_SERVICES
                .iter()
                .find(|svc| line.starts_with(&format!("{} ", svc.nix_option)))
            {
                if let Some(v) = parse_bool(line) {
                    cfg.services.insert(svc.id.to_string(), v);
                }
            }
        }
        cfg.normalize();
        Ok(cfg)
    }

    pub fn normalize(&mut self) {
        self.services.retain(|id, _| managed_service(id).is_some());
        if self
            .kernel
            .as_deref()
            .is_some_and(|k| validate_managed_kernel(k).is_err())
        {
            self.kernel = None;
        }
        self.packages
            .retain(|p| validate_managed_pkg_attr(p).is_ok());
        for p in &mut self.packages {
            *p = p.trim().to_string();
        }
        self.packages.sort();
        self.packages.dedup();
    }

    pub fn add_package(&mut self, attr: &str) -> Result<bool, String> {
        validate_managed_pkg_attr(attr)?;
        let clean = attr.trim().to_string();
        if self.packages.iter().any(|p| p == &clean) {
            return Ok(false);
        }
        self.packages.push(clean);
        self.normalize();
        Ok(true)
    }

    pub fn remove_package(&mut self, attr: &str) -> bool {
        let before = self.packages.len();
        let target = attr.trim();
        self.packages.retain(|p| p != target);
        self.packages.len() != before
    }

    pub fn has_package(&self, attr: &str) -> bool {
        let target = attr.trim();
        self.packages.iter().any(|p| p == target)
    }

    /// Render a clean, valid, deterministic NixOS module for `/etc/nixos/vexel-managed.nix`.
    pub fn to_nix_string(&self) -> Result<String, String> {
        let mut clean = self.clone();
        clean.normalize();
        if let Some(ref th) = clean.theme {
            validate_managed_theme(th)?;
        }
        for p in &clean.packages {
            validate_managed_pkg_attr(p)?;
        }

        let state_json = serde_json::to_string(&clean)
            .map_err(|e| format!("Failed to serialize vexel-managed state: {e}"))?;

        let mut vexel_os_lines = Vec::new();
        if let Some(ref th) = clean.theme {
            vexel_os_lines.push(format!("    theme = lib.mkForce \"{th}\";"));
        }
        if let Some(v) = clean.profile_dev {
            vexel_os_lines.push(format!("    profiles.dev.enable = lib.mkForce {v};"));
        }
        if let Some(v) = clean.profile_gaming {
            vexel_os_lines.push(format!("    profiles.gaming.enable = lib.mkForce {v};"));
        }
        if let Some(v) = clean.flatpak {
            vexel_os_lines.push(format!("    profiles.desktop.flatpak = lib.mkForce {v};"));
        }
        if let Some(v) = clean.snapshots {
            vexel_os_lines.push(format!("    snapshots.enable = lib.mkForce {v};"));
        }
        if let Some(v) = clean.tpm2 {
            vexel_os_lines.push(format!("    security.tpm2.enable = lib.mkForce {v};"));
        }
        if let Some(v) = clean.secure_boot {
            vexel_os_lines.push(format!("    security.secureBoot.enable = lib.mkForce {v};"));
        }
        if let Some(v) = clean.hibernation {
            vexel_os_lines.push(format!("    hibernation.enable = lib.mkForce {v};"));
        }
        if let Some(v) = clean.fingerprint {
            vexel_os_lines.push(format!("    hardware.fingerprint = lib.mkForce {v};"));
        }

        let mut vexel_de_lines = Vec::new();
        if let Some(v) = clean.ocr {
            vexel_de_lines.push(format!("    enableOcr = lib.mkForce {v};"));
        }
        if let Some(v) = clean.screen_recording {
            vexel_de_lines.push(format!("    enableScreenRecording = lib.mkForce {v};"));
        }

        let kernel_attr = clean
            .kernel
            .as_deref()
            .map(validate_managed_kernel)
            .transpose()?;
        let mut system_lines = Vec::new();
        if let Some(attr) = kernel_attr {
            system_lines.push(format!("  boot.kernelPackages = lib.mkForce pkgs.{attr};"));
        }
        for svc in MANAGED_SERVICES {
            if let Some(v) = clean.services.get(svc.id) {
                system_lines.push(format!("  {} = lib.mkForce {v};", svc.nix_option));
            }
        }

        let needs_lib = !vexel_os_lines.is_empty()
            || !vexel_de_lines.is_empty()
            || !system_lines.is_empty()
            || clean.allow_unfree.is_some();
        let needs_pkgs = !clean.packages.is_empty() || kernel_attr.is_some();
        let args = match (needs_lib, needs_pkgs) {
            (true, true) => "{ lib, pkgs, ... }:",
            (true, false) => "{ lib, ... }:",
            (false, true) => "{ pkgs, ... }:",
            (false, false) => "{ ... }:",
        };

        let mut out = String::new();
        out.push_str("# Managed declaratively by VEXEL Settings & VEXEL Store.\n");
        out.push_str("# Rollback-safe via NixOS generations; never modifies configuration.nix.\n");
        out.push_str(STATE_COMMENT_PREFIX);
        out.push_str(&state_json);
        out.push('\n');
        out.push_str(args);
        out.push_str("\n{\n");

        if !vexel_os_lines.is_empty() {
            out.push_str("  vexelOs = {\n");
            for l in &vexel_os_lines {
                out.push_str(l);
                out.push('\n');
            }
            out.push_str("  };\n");
        }

        if !vexel_de_lines.is_empty() {
            if !vexel_os_lines.is_empty() {
                out.push('\n');
            }
            out.push_str("  programs.vexel = {\n");
            for l in &vexel_de_lines {
                out.push_str(l);
                out.push('\n');
            }
            out.push_str("  };\n");
        }

        if !system_lines.is_empty() {
            if !vexel_os_lines.is_empty() || !vexel_de_lines.is_empty() {
                out.push('\n');
            }
            for l in &system_lines {
                out.push_str(l);
                out.push('\n');
            }
        }

        if let Some(unfree) = clean.allow_unfree {
            if !vexel_os_lines.is_empty() || !vexel_de_lines.is_empty() || !system_lines.is_empty()
            {
                out.push('\n');
            }
            out.push_str(&format!(
                "  nixpkgs.config.allowUnfree = lib.mkForce {unfree};\n"
            ));
        }

        if !clean.packages.is_empty() {
            if !vexel_os_lines.is_empty()
                || !vexel_de_lines.is_empty()
                || !system_lines.is_empty()
                || clean.allow_unfree.is_some()
            {
                out.push('\n');
            }
            out.push_str("  environment.systemPackages = with pkgs; [\n");
            for p in &clean.packages {
                out.push_str(&format!("    {p}\n"));
            }
            out.push_str("  ];\n");
        }

        out.push_str("}\n");
        Ok(out)
    }
}

/// Directory of the installed system's flake.
pub const SYSTEM_FLAKE_DIR: &str = "/etc/nixos";

#[derive(Debug, Clone, PartialEq, Eq)]
enum NixTok {
    Ident(String),
    /// A `"..."` string without interpolation.
    Str(String),
    /// A string whose value is not known from the text alone.
    Dynamic,
    Sym(char),
}

/// Just enough of Nix's lexical structure to find attribute names: comments and string
/// contents never look like code.
fn nix_tokens(src: &str) -> Vec<NixTok> {
    let b = src.as_bytes();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c == b'#' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i += 2;
        } else if c == b'"' {
            let mut value = Vec::new();
            let mut dynamic = false;
            i += 1;
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' && i + 1 < b.len() {
                    value.push(b[i + 1]);
                    i += 2;
                    continue;
                }
                dynamic |= b[i] == b'$' && b.get(i + 1) == Some(&b'{');
                value.push(b[i]);
                i += 1;
            }
            // An unterminated string names nothing.
            dynamic |= i >= b.len();
            i += 1;
            toks.push(match String::from_utf8(value) {
                Ok(v) if !dynamic => NixTok::Str(v),
                _ => NixTok::Dynamic,
            });
        } else if c == b'\'' && b.get(i + 1) == Some(&b'\'') {
            i += 2;
            while i < b.len() {
                if b[i] == b'\'' && b.get(i + 1) == Some(&b'\'') {
                    // Three quotes, `''$` and `''\` are escapes inside the string.
                    match b.get(i + 2) {
                        Some(b'\'') | Some(b'$') | Some(b'\\') => i += 3,
                        _ => break,
                    }
                } else {
                    i += 1;
                }
            }
            i += 2;
            toks.push(NixTok::Dynamic);
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len()
                && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'-' | b'\''))
            {
                i += 1;
            }
            toks.push(NixTok::Ident(src[start..i].to_string()));
        } else {
            if c.is_ascii() {
                toks.push(NixTok::Sym(c as char));
            }
            i += 1;
        }
    }
    toks
}

/// Names the text of a `flake.nix` defines under `nixosConfigurations`, in the two usual
/// spellings (`nixosConfigurations.<name> = …` and `nixosConfigurations = { <name> = …; }`).
/// Names that are computed are not found.
pub fn flake_nixos_configurations(flake_nix: &str) -> Vec<String> {
    let toks = nix_tokens(flake_nix);
    let name_at = |i: usize| match toks.get(i) {
        Some(NixTok::Ident(n)) | Some(NixTok::Str(n)) => Some(n.clone()),
        _ => None,
    };
    let is = |i: usize, c: char| toks.get(i) == Some(&NixTok::Sym(c));
    let mut names: Vec<String> = Vec::new();
    let mut add = |name: String| {
        if !names.contains(&name) {
            names.push(name);
        }
    };
    for (i, tok) in toks.iter().enumerate() {
        if !matches!(tok, NixTok::Ident(id) if id == "nixosConfigurations") {
            continue;
        }
        if is(i + 1, '.') && is(i + 3, '=') {
            if let Some(name) = name_at(i + 2) {
                add(name);
            }
        } else if is(i + 1, '=') && is(i + 2, '{') {
            let mut depth = 1usize;
            let mut at_start = true;
            let mut j = i + 3;
            while depth > 0 && j < toks.len() {
                match &toks[j] {
                    NixTok::Sym('{' | '(' | '[') => depth += 1,
                    NixTok::Sym('}' | ')' | ']') => depth -= 1,
                    _ if depth == 1 && at_start && is(j + 1, '=') => {
                        if let Some(name) = name_at(j) {
                            add(name);
                        }
                    }
                    _ => {}
                }
                at_start = depth == 1 && toks[j] == NixTok::Sym(';');
                j += 1;
            }
        }
    }
    names
}

fn is_plain_flake_attr(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// What to pass to `nixos-rebuild --flake`.
///
/// Without an attribute nixos-rebuild builds `nixosConfigurations.<current hostname>`. The
/// installer names the configuration after the hostname chosen at install time, so a
/// renamed machine (`vexelOs.hostName`/`networking.hostName` changed) would look for a
/// configuration that does not exist. The name is therefore taken from the flake itself:
/// its only configuration, or the one called like the host when there are several.
pub fn rebuild_flake_ref(flake_dir: &str, flake_nix: Option<&str>, hostname: &str) -> String {
    let names = flake_nix
        .map(flake_nixos_configurations)
        .unwrap_or_default();
    let pick = match names.as_slice() {
        [only] => Some(only.as_str()),
        many => many.iter().map(String::as_str).find(|n| *n == hostname),
    };
    match pick.filter(|n| is_plain_flake_attr(n)) {
        Some(name) => format!("{flake_dir}#{name}"),
        None => flake_dir.to_string(),
    }
}

/// [`rebuild_flake_ref`] for the flake in `flake_dir` on this machine.
pub fn system_flake_ref(flake_dir: &str) -> String {
    let flake_nix = fs::read_to_string(Path::new(flake_dir).join("flake.nix")).ok();
    let hostname = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    rebuild_flake_ref(flake_dir, flake_nix.as_deref(), hostname.trim())
}

/// Root-side apply script shared by `vexel-settings` and `vexel-store`.
///
/// Arguments: `$1` staged new file, `$2` staged copy of the content the caller based its edit
/// on (empty string = the file must not exist yet), `$3` `1` to run `nixos-rebuild switch`,
/// `$4` the flake to build (see [`system_flake_ref`]; `/etc/nixos` when missing).
/// Refuses to write when the live file changed since it was read, replaces it atomically
/// (`mv` within `/etc/nixos`) and restores the previous file when the rebuild fails. A failure
/// after the system profile was switched (typically a service that does not start) keeps the
/// new file: the system was built from it, and with the old one the next rebuild would
/// silently take the change back. The script then succeeds and says so in its last line.
pub const MANAGED_APPLY_SCRIPT: &str = r#"set -eu
export PATH="/run/wrappers/bin:/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:${PATH:-/usr/bin:/bin}"
src="$1"
expected="$2"
rebuild="$3"
flake="${4:-/etc/nixos}"
target=/etc/nixos/vexel-managed.nix
if [ -n "$expected" ]; then
  if ! cmp -s "$expected" "$target"; then
    echo "/etc/nixos/vexel-managed.nix was changed in the meantime; reopen and try again." >&2
    exit 3
  fi
elif [ -e "$target" ]; then
  echo "/etc/nixos/vexel-managed.nix was created in the meantime; reopen and try again." >&2
  exit 3
fi
backup=""
if [ -e "$target" ]; then
  backup=$(mktemp /etc/nixos/.vexel-managed.nix.bak.XXXXXX)
  cp -p "$target" "$backup"
fi
new=$(mktemp /etc/nixos/.vexel-managed.nix.new.XXXXXX)
trap 'rm -f "$new"' EXIT
cat "$src" > "$new"
chmod 0644 "$new"
mv -f "$new" "$target"
if [ "$rebuild" = 1 ]; then
  profile=/nix/var/nix/profiles/system
  before=$(readlink -f "$profile" || true)
  echo "==> nixos-rebuild switch --flake $flake"
  if ! nixos-rebuild switch --flake "$flake"; then
    if [ "$(readlink -f "$profile" || true)" = "$before" ]; then
      if [ -n "$backup" ]; then mv -f "$backup" "$target"; else rm -f "$target"; fi
      echo "nixos-rebuild failed; the previous /etc/nixos/vexel-managed.nix was restored." >&2
      exit 1
    fi
    echo "==> switched to the new system, but activating it reported errors; /etc/nixos/vexel-managed.nix was kept." >&2
  fi
fi
if [ -n "$backup" ]; then rm -f "$backup"; fi
"#;

/// True when `content` is exactly what VEXEL itself writes: either the installer's empty
/// placeholder module or a file rendered by [`VexelManagedConfig::to_nix_string`].
/// Anything else was edited by hand and must not be overwritten silently.
pub fn is_managed_nix_pristine(content: &str) -> bool {
    let body: String = content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join("")
        .split_whitespace()
        .collect();
    if body == "{...}:{}" {
        return true;
    }
    if !content
        .lines()
        .any(|l| l.trim().starts_with(STATE_COMMENT_PREFIX))
    {
        return false;
    }
    match VexelManagedConfig::parse_nix(content).and_then(|c| c.to_nix_string()) {
        Ok(rendered) => rendered.trim_end() == content.trim_end(),
        Err(_) => false,
    }
}

/// Read the live `vexel-managed.nix` for an edit: returns the raw content (None when absent)
/// and the parsed state. Fails when the file was edited by hand.
pub fn read_managed_nix_for_edit() -> Result<(Option<String>, VexelManagedConfig), String> {
    match fs::read_to_string(VEXEL_MANAGED_NIX_PATH) {
        Ok(content) => {
            if !is_managed_nix_pristine(&content) {
                return Err(vexel_i18n::tf(
                    "sys.managed.hand_edited",
                    &[("path", VEXEL_MANAGED_NIX_PATH)],
                ));
            }
            let cfg = VexelManagedConfig::parse_nix(&content)?;
            Ok((Some(content), cfg))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok((None, VexelManagedConfig::default()))
        }
        Err(e) => Err(format!("{VEXEL_MANAGED_NIX_PATH}: {e}")),
    }
}

/// Files staged with mode 0600 under `$XDG_RUNTIME_DIR` for [`MANAGED_APPLY_SCRIPT`];
/// removed on drop.
pub struct StagedManagedApply {
    new_file: std::path::PathBuf,
    expected_file: Option<std::path::PathBuf>,
}

impl StagedManagedApply {
    pub fn new(cfg: &VexelManagedConfig, expected: Option<&str>) -> Result<Self, String> {
        let nix_content = cfg.to_nix_string()?;
        let new_file = write_private_temp("new", &nix_content)?;
        let mut staged = Self {
            new_file,
            expected_file: None,
        };
        if let Some(exp) = expected {
            staged.expected_file = Some(write_private_temp("expected", exp)?);
        }
        Ok(staged)
    }

    /// Positional arguments for [`MANAGED_APPLY_SCRIPT`].
    pub fn script_args(&self, rebuild: bool) -> [String; 4] {
        [
            self.new_file.display().to_string(),
            self.expected_file
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            if rebuild { "1".into() } else { "0".into() },
            system_flake_ref(SYSTEM_FLAKE_DIR),
        ]
    }
}

impl Drop for StagedManagedApply {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.new_file);
        if let Some(ref p) = self.expected_file {
            let _ = fs::remove_file(p);
        }
    }
}

fn write_private_temp(kind: &str, content: &str) -> Result<std::path::PathBuf, String> {
    use std::io::{Read, Write};
    use std::os::unix::fs::OpenOptionsExt;

    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_dir())
        .ok_or_else(|| "XDG_RUNTIME_DIR is not set; cannot stage vexel-managed.nix".to_string())?;
    let mut rnd = [0u8; 8];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut rnd))
        .map_err(|e| format!("Failed to read /dev/urandom: {e}"))?;
    let suffix: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
    let path = dir.join(format!("vexel-managed-{kind}-{suffix}.nix"));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("Failed to stage vexel-managed.nix: {e}"))?;
    f.write_all(content.as_bytes())
        .map_err(|e| format!("Failed to stage vexel-managed.nix: {e}"))?;
    Ok(path)
}

impl VexelManagedConfig {
    /// Three-way merge: take every field the user changed between `base` (what the editor
    /// loaded) and `self` (the edited state) and apply it on top of `current` (the live file),
    /// so concurrent edits from another app (e.g. packages added in VEXEL Store) survive.
    pub fn merged_onto(&self, base: &Self, current: &Self) -> Self {
        fn pick<T: Clone + PartialEq>(edited: &T, base: &T, current: &T) -> T {
            if edited != base {
                edited.clone()
            } else {
                current.clone()
            }
        }
        let mut packages: Vec<String> = current
            .packages
            .iter()
            .filter(|p| !(base.packages.contains(p) && !self.packages.contains(p)))
            .cloned()
            .collect();
        for p in &self.packages {
            if !base.packages.contains(p) && !packages.contains(p) {
                packages.push(p.clone());
            }
        }
        let mut out = Self {
            theme: pick(&self.theme, &base.theme, &current.theme),
            profile_dev: pick(&self.profile_dev, &base.profile_dev, &current.profile_dev),
            profile_gaming: pick(
                &self.profile_gaming,
                &base.profile_gaming,
                &current.profile_gaming,
            ),
            flatpak: pick(&self.flatpak, &base.flatpak, &current.flatpak),
            snapshots: pick(&self.snapshots, &base.snapshots, &current.snapshots),
            tpm2: pick(&self.tpm2, &base.tpm2, &current.tpm2),
            secure_boot: pick(&self.secure_boot, &base.secure_boot, &current.secure_boot),
            hibernation: pick(&self.hibernation, &base.hibernation, &current.hibernation),
            fingerprint: pick(&self.fingerprint, &base.fingerprint, &current.fingerprint),
            ocr: pick(&self.ocr, &base.ocr, &current.ocr),
            screen_recording: pick(
                &self.screen_recording,
                &base.screen_recording,
                &current.screen_recording,
            ),
            packages,
            allow_unfree: pick(
                &self.allow_unfree,
                &base.allow_unfree,
                &current.allow_unfree,
            ),
            kernel: pick(&self.kernel, &base.kernel, &current.kernel),
            services: current.services.clone(),
        };
        // Per service, like packages: keep the other app's changes to services this edit
        // left alone.
        for svc in MANAGED_SERVICES {
            let edited = self.services.get(svc.id);
            if edited != base.services.get(svc.id) {
                match edited {
                    Some(v) => out.services.insert(svc.id.to_string(), *v),
                    None => out.services.remove(svc.id),
                };
            }
        }
        out.normalize();
        out
    }
}

/// Lines of a failed rebuild that are shown without opening the log.
pub const REBUILD_EXCERPT_LINES: usize = 40;

/// Exit status of [`MANAGED_APPLY_SCRIPT`] when the live file changed since it was read.
const MANAGED_APPLY_STALE: i32 = 3;

/// What [`MANAGED_APPLY_SCRIPT`] prints before it starts the rebuild.
const REBUILD_MARKER: &str = "==> nixos-rebuild";

/// What [`MANAGED_APPLY_SCRIPT`] prints when the new system is in place, but activating it
/// failed in part.
const SWITCHED_WITH_ERRORS_MARKER: &str = "==> switched to the new system, but";

/// Why applying `vexel-managed.nix` failed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManagedApplyFailure {
    /// One line for a status bar.
    pub summary: String,
    /// The telling part of the rebuild's output ([`rebuild_error_excerpt`]). Empty when the
    /// rebuild never started (declined password prompt, file edited by hand, …).
    pub excerpt: Vec<String>,
    /// Number of lines in the complete output.
    pub log_lines: usize,
    /// Where the complete output was saved.
    pub log_path: Option<std::path::PathBuf>,
}

impl From<String> for ManagedApplyFailure {
    fn from(summary: String) -> Self {
        Self {
            summary,
            ..Default::default()
        }
    }
}

/// A line of command output as a terminal would have left it: without escape sequences and
/// without what a carriage return overwrote.
fn clean_log_line(line: &str) -> String {
    let line = line.trim_end_matches('\r');
    let line = line.rsplit('\r').next().unwrap_or(line);
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        // CSI: ESC [ parameters, closed by a byte from @ to ~. Other escapes are two bytes.
        if chars.next() == Some('[') {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        }
    }
    out.truncate(out.trim_end().len());
    out
}

/// The part of a failed `nixos-rebuild`'s output that says what went wrong, at most
/// `max_lines` lines.
///
/// Nix puts the cause first and the consequences after it: an evaluation error ends its
/// trace with an indented `error:` and the message, a failed build starts with
/// `error: builder for … failed` and its last log lines, followed by one
/// `error: … dependencies of derivation … failed to build` per dependent. So the excerpt
/// starts at the last `error:` that is not such a follow-up; without any, it is the end of
/// the output. The indentation of the first line is removed from all of them.
pub fn rebuild_error_excerpt(output: &str, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = output.lines().map(clean_log_line).collect();
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let is_error = |l: &String| l.trim_start().starts_with("error:");
    let is_follow_up = |l: &String| l.contains("dependencies of derivation");
    let anchor = lines
        .iter()
        .rposition(|l| is_error(l) && !is_follow_up(l))
        .or_else(|| lines.iter().rposition(is_error));
    let (start, end) = match anchor {
        Some(a) => (a, lines.len().min(a + max_lines)),
        None => (lines.len().saturating_sub(max_lines), lines.len()),
    };
    let mut excerpt: Vec<String> = lines.drain(start..end).collect();
    // Nix indents the message of an evaluation error under its trace: move the block left
    // by what its first line is indented.
    let leading = |l: &String| l.len() - l.trim_start_matches(' ').len();
    let indent = excerpt.first().map(leading).unwrap_or(0);
    for line in &mut excerpt {
        line.drain(..indent.min(leading(line)));
    }
    excerpt
}

/// The line of an excerpt that fits a status bar: the error message itself.
pub fn rebuild_error_summary(excerpt: &[String]) -> Option<String> {
    let first = excerpt.first()?.trim();
    let line = if first == "error:" {
        // Nix prints a bare `error:` above a trace.
        excerpt
            .iter()
            .skip(1)
            .map(|l| l.trim())
            .find(|l| !l.is_empty())?
    } else if first.starts_with("error:") {
        first
    } else {
        excerpt
            .iter()
            .rev()
            .map(|l| l.trim())
            .find(|l| !l.is_empty())?
    };
    Some(line.to_string())
}

/// Where the complete output of the last failed rebuild is kept
/// (`$XDG_STATE_HOME/vexel/system-rebuild.log`, default `~/.local/state/vexel/…`).
pub fn rebuild_log_path() -> Option<std::path::PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state"))
        })?;
    Some(state.join("vexel/system-rebuild.log"))
}

fn save_rebuild_log(path: &Path, log: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // Build output can quote configuration values: readable by the user only.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(log.as_bytes())
}

/// Describes a failed run of [`MANAGED_APPLY_SCRIPT`] from its complete output and saves
/// that output to `log_path` when a rebuild was part of it.
fn managed_apply_failure(log: &str, log_path: Option<&Path>) -> ManagedApplyFailure {
    let excerpt = rebuild_error_excerpt(log, REBUILD_EXCERPT_LINES);
    let summary = rebuild_error_summary(&excerpt)
        .unwrap_or_else(|| vexel_i18n::t("sys.managed.apply_failed"));
    if !log.contains(REBUILD_MARKER) {
        return summary.into();
    }
    let saved = log_path.filter(|p| save_rebuild_log(p, log).is_ok());
    ManagedApplyFailure {
        summary,
        excerpt,
        log_lines: log.lines().count(),
        log_path: saved.map(Path::to_path_buf),
    }
}

/// `None` if [`MANAGED_APPLY_SCRIPT`], which printed `log`, did all it should. Otherwise the new
/// system is in place, but activating it reported errors: the units that did not start, as far
/// as the output names them.
pub fn switched_with_errors(log: &str) -> Option<Option<String>> {
    if !log.contains(SWITCHED_WITH_ERRORS_MARKER) {
        return None;
    }
    let units = log
        .lines()
        .map(clean_log_line)
        .filter_map(|l| {
            l.split_once("the following units failed:")
                .map(|(_, units)| units.trim().to_string())
        })
        .find(|units| !units.is_empty());
    Some(units)
}

/// The status text for a system that was switched while its activation reported errors: names
/// the `units` that did not start and where the output was saved.
fn switched_with_errors_text(units: Option<&str>, log: &str, log_path: Option<&Path>) -> String {
    let mut text = match units {
        Some(units) => vexel_i18n::tf("sys.managed.applied_units_failed", &[("units", units)]),
        None => vexel_i18n::t("sys.managed.applied_with_errors"),
    };
    if let Some(path) = log_path.filter(|p| save_rebuild_log(p, log).is_ok()) {
        text.push(' ');
        text.push_str(&vexel_i18n::tf(
            "sys.managed.log_saved",
            &[("path", &path.display().to_string())],
        ));
    }
    text
}

/// Runs `cmd` with stdout and stderr on one pipe, so the output keeps the order in which it
/// was written.
fn run_with_merged_output(
    mut cmd: std::process::Command,
) -> std::io::Result<(std::process::ExitStatus, String)> {
    use std::io::Read;

    let (mut reader, writer) = std::io::pipe()?;
    cmd.stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    let mut child = cmd.spawn()?;
    // The command holds the writing ends: without dropping it the read below never ends.
    drop(cmd);
    let mut out = Vec::new();
    let read = reader.read_to_end(&mut out);
    let status = child.wait()?;
    read?;
    Ok((status, String::from_utf8_lossy(&out).into_owned()))
}

/// Apply the user's edits (`edited` relative to `base`) onto the live `vexel-managed.nix`
/// and optionally run `nixos-rebuild switch` on the system flake. Returns the status text and
/// the state that is now on disk, or what went wrong with the output that shows it.
pub fn apply_managed_nix_detailed(
    base: &VexelManagedConfig,
    edited: &VexelManagedConfig,
    rebuild: bool,
) -> Result<(String, VexelManagedConfig), ManagedApplyFailure> {
    let (current_raw, current) = read_managed_nix_for_edit()?;
    let merged = edited.merged_onto(base, &current);
    let staged = StagedManagedApply::new(&merged, current_raw.as_deref())?;
    let mut cmd = crate::privilege::privileged_command("sh")
        .ok_or_else(|| vexel_i18n::t("sys.no_elevator"))?;
    cmd.args(["-c", MANAGED_APPLY_SCRIPT, "vexel-managed-apply"])
        .args(staged.script_args(rebuild));
    let out = run_with_merged_output(cmd);
    drop(staged);

    match out {
        Ok((status, log)) if status.success() => {
            let text = match switched_with_errors(&log) {
                Some(units) => {
                    switched_with_errors_text(units.as_deref(), &log, rebuild_log_path().as_deref())
                }
                None if rebuild => vexel_i18n::t("sys.managed.applied"),
                None => vexel_i18n::t("sys.managed.saved"),
            };
            Ok((text, merged))
        }
        // The script's own refusal: the file is no longer what the edit was based on.
        Ok((status, _)) if status.code() == Some(MANAGED_APPLY_STALE) => Err(vexel_i18n::tf(
            "sys.managed.changed_meanwhile",
            &[("path", VEXEL_MANAGED_NIX_PATH)],
        )
        .into()),
        Ok((_, log)) => Err(managed_apply_failure(&log, rebuild_log_path().as_deref())),
        Err(e) => {
            Err(vexel_i18n::tf("sys.managed.script_failed", &[("error", &e.to_string())]).into())
        }
    }
}

/// [`apply_managed_nix_detailed`] with the failure reduced to its summary line.
pub fn apply_managed_nix(
    base: &VexelManagedConfig,
    edited: &VexelManagedConfig,
    rebuild: bool,
) -> Result<(String, VexelManagedConfig), String> {
    apply_managed_nix_detailed(base, edited, rebuild).map_err(|f| f.summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `vexel-install` writes (vexel-os, `generator.rs`).
    const INSTALLED_FLAKE: &str = r#"{
  description = "VEXEL OS system configuration for thinkpad";

  inputs = {
    # Released systems follow the `stable` branch; `main` carries unreleased development.
    vexel-os.url = "github:mlsen/vexel-os/stable";
    nixpkgs.follows = "vexel-os/nixpkgs";
    disko.follows = "vexel-os/disko";
  };

  outputs = { self, nixpkgs, vexel-os, disko, ... }: {
    nixosConfigurations."thinkpad" = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        vexel-os.nixosModules.vexel-os
        ./configuration.nix
      ];
    };
  };
}
"#;

    #[test]
    fn finds_the_configurations_a_flake_defines() {
        assert_eq!(flake_nixos_configurations(INSTALLED_FLAKE), ["thinkpad"]);
        let dotted = r#"{
  outputs = { self, nixpkgs, ... }: {
    packages.x86_64-linux.iso = self.nixosConfigurations.vexel-iso.config.system.build.isoImage;
    # nixosConfigurations.commented = 1;
    description = "nixosConfigurations.in-a-string = 1;";
    nixosConfigurations.vexel-iso = nixpkgs.lib.nixosSystem { };
    nixosConfigurations.vexel-os-test = nixpkgs.lib.nixosSystem {
      modules = [ { vexelOs = { hostName = "vexel-test"; }; } ];
    };
  };
}"#;
        assert_eq!(
            flake_nixos_configurations(dotted),
            ["vexel-iso", "vexel-os-test"]
        );
        let nested = r#"{
  outputs = inputs: {
    nixosConfigurations = {
      /* nope = 1; */
      laptop = mk { networking = { hostName = "inner"; }; extra = ''
        tower = 1;
      ''; };
      "my.server" = mk [ { a = 1; } ];
      "${dynamic}" = mk { };
      inherit (other) imported;
    };
    devShells = { not-a-system = 1; };
  };
}"#;
        assert_eq!(flake_nixos_configurations(nested), ["laptop", "my.server"]);
        assert!(flake_nixos_configurations("{ outputs = _: { }; }").is_empty());
        assert!(flake_nixos_configurations("nixosConfigurations.\"unterminated = 1;").is_empty());
    }

    #[test]
    fn rebuilds_survive_a_changed_hostname() {
        // The machine was renamed after the installation: the configuration keeps its name.
        assert_eq!(
            rebuild_flake_ref("/etc/nixos", Some(INSTALLED_FLAKE), "workstation"),
            "/etc/nixos#thinkpad"
        );
        assert_eq!(
            rebuild_flake_ref("/etc/nixos", Some(INSTALLED_FLAKE), "thinkpad"),
            "/etc/nixos#thinkpad"
        );
        let two = "{ nixosConfigurations.a = 1; nixosConfigurations.b = 2; }";
        assert_eq!(
            rebuild_flake_ref("/etc/nixos", Some(two), "b"),
            "/etc/nixos#b"
        );
        // Nothing to go by: nixos-rebuild decides (and names the attribute it misses).
        assert_eq!(
            rebuild_flake_ref("/etc/nixos", Some(two), "c"),
            "/etc/nixos"
        );
        assert_eq!(rebuild_flake_ref("/etc/nixos", None, "c"), "/etc/nixos");
        // A name that would not survive as `dir#name` is left to nixos-rebuild as well.
        let odd = r#"{ nixosConfigurations."my host" = 1; }"#;
        assert_eq!(
            rebuild_flake_ref("/etc/nixos", Some(odd), "x"),
            "/etc/nixos"
        );
    }

    /// Runs the apply script in a sandbox directory with a `nixos-rebuild` made of `body`
    /// (`$PROFILE` is the system profile). Returns exit status, output and the file after it.
    fn run_apply_script(label: &str, body: &str) -> (i32, String, String) {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let dir = std::env::temp_dir().join(format!("vexel-apply-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let etc = dir.join("etc");
        let bin = dir.join("bin");
        fs::create_dir_all(&etc).unwrap();
        fs::create_dir_all(&bin).unwrap();
        fs::write(etc.join("vexel-managed.nix"), "old\n").unwrap();
        fs::write(dir.join("new"), "new\n").unwrap();
        fs::write(dir.join("expected"), "old\n").unwrap();
        for system in ["system-1", "system-2"] {
            fs::create_dir(dir.join(system)).unwrap();
        }
        let profile = dir.join("profile");
        symlink(dir.join("system-1"), &profile).unwrap();
        let tool = bin.join("nixos-rebuild");
        fs::write(
            &tool,
            format!(
                "#!/bin/sh\nPROFILE={}\nNEXT={}\n{body}\n",
                profile.display(),
                dir.join("system-2").display()
            ),
        )
        .unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();

        let script = MANAGED_APPLY_SCRIPT
            .replace("/etc/nixos", &etc.display().to_string())
            .replace(
                "/nix/var/nix/profiles/system",
                &profile.display().to_string(),
            )
            .replace(
                "export PATH=\"",
                &format!("export PATH=\"{}:", bin.display()),
            );
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", &script, "apply"])
            .arg(dir.join("new"))
            .arg(dir.join("expected"))
            .args(["1", "flake"]);
        let (status, log) = run_with_merged_output(cmd).unwrap();
        let file = fs::read_to_string(etc.join("vexel-managed.nix")).unwrap();
        assert_eq!(
            fs::read_dir(&etc).unwrap().count(),
            1,
            "no backup or staged file is left behind"
        );
        let _ = fs::remove_dir_all(&dir);
        (status.code().unwrap(), log, file)
    }

    #[test]
    fn apply_script_keeps_the_file_the_running_system_was_built_from() {
        // The build fails: nothing was switched, the old file comes back.
        let (code, log, file) = run_apply_script("build", "echo 'error: boom' >&2; exit 1");
        assert_eq!((code, file.as_str()), (1, "old\n"));
        assert!(log.contains("was restored"), "{log}");

        // The system was switched, then a service did not start.
        let (code, log, file) = run_apply_script(
            "activate",
            "ln -sfn \"$NEXT\" \"$PROFILE\"\n\
             echo 'warning: the following units failed: foo.service' >&2; exit 4",
        );
        assert_eq!((code, file.as_str()), (0, "new\n"), "{log}");
        assert!(!log.contains("was restored"), "{log}");
        let units = switched_with_errors(&log).expect("the marker");
        assert_eq!(units.as_deref(), Some("foo.service"), "{log}");
        assert!(switched_with_errors_text(units.as_deref(), &log, None).contains("foo.service"));
        assert_eq!(
            switched_with_errors_text(None, "bootloader trouble", None),
            vexel_i18n::t("sys.managed.applied_with_errors")
        );

        let (code, log, file) = run_apply_script("ok", "ln -sfn \"$NEXT\" \"$PROFILE\"");
        assert_eq!((code, file.as_str()), (0, "new\n"));
        assert_eq!(switched_with_errors(&log), None);
    }

    #[test]
    fn apply_script_builds_the_flake_it_is_given() {
        assert!(MANAGED_APPLY_SCRIPT.contains(r#"flake="${4:-/etc/nixos}""#));
        assert!(MANAGED_APPLY_SCRIPT.contains(r#"nixos-rebuild switch --flake "$flake""#));
    }

    const EVAL_ERROR_LOG: &str = "\
==> nixos-rebuild switch --flake /etc/nixos#thinkpad
building the system configuration...
error:
       … while calling the 'head' builtin
         at /nix/store/abc-source/lib/attrsets.nix:1575:11:
       … while evaluating the attribute 'value'
       (stack trace truncated; use '--show-trace' to show the full trace)

       error: The option `services.opensshh' does not exist. Definition values:
       - In `/nix/store/def-source/vexel-managed.nix':
           {
             enable = true;
           }
nixos-rebuild failed; the previous /etc/nixos/vexel-managed.nix was restored.
";

    const BUILD_ERROR_LOG: &str = "\
==> nixos-rebuild switch --flake /etc/nixos#thinkpad
building the system configuration...
these 3 derivations will be built:
  /nix/store/aaa-foo-1.0.drv
error: builder for '/nix/store/aaa-foo-1.0.drv' failed with exit code 1;
       last 3 log lines:
       > checking for libbar... no
       > configure: error: libbar not found
       > \x1b[31;1mfatal\x1b[0m
       For full logs, run 'nix log /nix/store/aaa-foo-1.0.drv'.
error: 1 dependencies of derivation '/nix/store/bbb-system-path.drv' failed to build
error: 1 dependencies of derivation '/nix/store/ccc-nixos-system-thinkpad.drv' failed to build
nixos-rebuild failed; the previous /etc/nixos/vexel-managed.nix was restored.
";

    #[test]
    fn excerpt_of_a_failed_rebuild_starts_at_the_cause() {
        let eval = rebuild_error_excerpt(EVAL_ERROR_LOG, 40);
        assert_eq!(
            eval,
            [
                "error: The option `services.opensshh' does not exist. Definition values:",
                "- In `/nix/store/def-source/vexel-managed.nix':",
                "    {",
                "      enable = true;",
                "    }",
                "nixos-rebuild failed; the previous /etc/nixos/vexel-managed.nix was restored.",
            ]
        );
        assert_eq!(
            rebuild_error_summary(&eval).as_deref(),
            Some("error: The option `services.opensshh' does not exist. Definition values:")
        );

        // A failed build: the builder's log, not the "dependencies failed" lines after it.
        let build = rebuild_error_excerpt(BUILD_ERROR_LOG, 40);
        assert!(build[0].starts_with("error: builder for '/nix/store/aaa-foo-1.0.drv' failed"));
        assert!(build.contains(&"       > configure: error: libbar not found".to_string()));
        assert_eq!(build[4], "       > fatal", "escape sequences are removed");
        assert_eq!(build.len(), 9);
        assert!(rebuild_error_summary(&build)
            .unwrap()
            .starts_with("error: builder for"));

        // Only follow-up errors: better than nothing.
        let only = "a\nerror: 1 dependencies of derivation 'x' failed to build\nb\n";
        assert_eq!(rebuild_error_excerpt(only, 40).len(), 2);
    }

    #[test]
    fn excerpt_is_capped_and_falls_back_to_the_tail() {
        let long: String = (1..=100).map(|i| format!("line {i}\n")).collect();
        let tail = rebuild_error_excerpt(&long, 40);
        assert_eq!(tail.len(), 40);
        assert_eq!(tail[0], "line 61");
        assert_eq!(tail[39], "line 100");
        assert_eq!(rebuild_error_summary(&tail).as_deref(), Some("line 100"));

        // From the error on, the beginning carries the message.
        let after: String = format!("noise\nerror: boom\n{long}");
        let capped = rebuild_error_excerpt(&after, 40);
        assert_eq!(capped.len(), 40);
        assert_eq!(capped[0], "error: boom");

        // A bare `error:` above a trace: the summary is the first line with content.
        let bare = [
            "error:".to_string(),
            String::new(),
            "   … while x".to_string(),
        ];
        assert_eq!(rebuild_error_summary(&bare).as_deref(), Some("… while x"));

        assert!(rebuild_error_excerpt("", 40).is_empty());
        assert!(rebuild_error_excerpt("\n\n", 40).is_empty());
        assert_eq!(rebuild_error_summary(&[]), None);
        // Progress output that rewrites its line.
        assert_eq!(clean_log_line("copying 1/3\rcopying 3/3\r"), "copying 3/3");
    }

    #[test]
    fn failure_keeps_the_whole_log_only_for_a_rebuild() {
        let dir = std::env::temp_dir().join(format!("vexel-rebuild-log-{}", std::process::id()));
        let path = dir.join("state/vexel/system-rebuild.log");

        let failure = managed_apply_failure(BUILD_ERROR_LOG, Some(&path));
        assert!(failure.summary.starts_with("error: builder for"));
        assert_eq!(failure.excerpt.len(), 9);
        assert_eq!(failure.log_lines, 13);
        assert_eq!(failure.log_path.as_deref(), Some(path.as_path()));
        assert_eq!(fs::read_to_string(&path).unwrap(), BUILD_ERROR_LOG);
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // The password prompt was dismissed: one line, nothing to expand, the old log stays.
        let declined = managed_apply_failure(
            "Error executing command as another user: Request dismissed\n",
            Some(&path),
        );
        assert_eq!(
            declined,
            ManagedApplyFailure::from(
                "Error executing command as another user: Request dismissed".to_string()
            )
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), BUILD_ERROR_LOG);
        assert_eq!(
            managed_apply_failure("", None).summary,
            vexel_i18n::t("sys.managed.apply_failed")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merged_output_keeps_the_order_of_both_streams() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "echo one; echo two >&2; echo three; exit 4"]);
        let (status, out) = run_with_merged_output(cmd).unwrap();
        assert_eq!(status.code(), Some(4));
        assert_eq!(out, "one\ntwo\nthree\n");
    }

    #[test]
    fn kernel_and_services_only_from_allowlists() {
        // A tampered state comment must not get unknown services or kernels into the file.
        let nix = concat!(
            "# vexel-managed-state: ",
            r#"{"kernel":"pkgs.evil","services":{"ssh":true,"x.y.z\nrm":true}}"#,
            "\n{ ... }:\n{\n}\n"
        );
        let cfg = VexelManagedConfig::parse_nix(nix).unwrap();
        assert_eq!(cfg.kernel, None);
        assert_eq!(cfg.services, [("ssh".to_string(), true)].into());

        let only_kernel = VexelManagedConfig {
            kernel: Some("latest".into()),
            ..Default::default()
        };
        let out = only_kernel.to_nix_string().unwrap();
        assert!(out.contains("{ lib, pkgs, ... }:"), "{out}");
        assert!(out.contains("boot.kernelPackages = lib.mkForce pkgs.linuxPackages_latest;"));
        let unknown = VexelManagedConfig {
            kernel: Some("hardened".into()),
            ..Default::default()
        };
        assert!(!unknown.to_nix_string().unwrap().contains("kernelPackages"));
    }

    #[test]
    fn roundtrips_managed_nix_with_all_options_and_packages() {
        let mut cfg = VexelManagedConfig {
            theme: Some("catppuccin-mocha".into()),
            profile_dev: Some(true),
            profile_gaming: Some(false),
            flatpak: Some(true),
            snapshots: Some(true),
            tpm2: Some(true),
            secure_boot: Some(false),
            hibernation: Some(true),
            fingerprint: Some(true),
            ocr: Some(true),
            screen_recording: Some(true),
            packages: vec!["vlc".into(), "ripgrep".into(), "vlc".into()],
            allow_unfree: Some(true),
            kernel: Some("zen".into()),
            services: [("ssh".to_string(), true), ("printing".to_string(), false)].into(),
        };
        assert!(cfg.add_package("htop").unwrap());
        assert!(!cfg.add_package("htop").unwrap());

        let nix = cfg.to_nix_string().expect("render valid nix");
        assert!(nix.contains("{ lib, pkgs, ... }:"));
        assert!(nix.contains("theme = lib.mkForce \"catppuccin-mocha\";"));
        assert!(nix.contains("snapshots.enable = lib.mkForce true;"));
        assert!(nix.contains("security.tpm2.enable = lib.mkForce true;"));
        assert!(nix.contains("enableOcr = lib.mkForce true;"));
        assert!(nix.contains("    htop\n"));
        assert!(nix.contains("    ripgrep\n"));
        assert!(nix.contains("    vlc\n"));
        assert!(nix.contains("  boot.kernelPackages = lib.mkForce pkgs.linuxPackages_zen;\n"));
        assert!(nix.contains("  services.openssh.enable = lib.mkForce true;\n"));
        assert!(nix.contains("  services.printing.enable = lib.mkForce false;\n"));

        let parsed = VexelManagedConfig::parse_nix(&nix).expect("parse roundtrip");
        assert_eq!(parsed.theme.as_deref(), Some("catppuccin-mocha"));
        assert_eq!(parsed.packages, vec!["htop", "ripgrep", "vlc"]);
        assert_eq!(parsed.snapshots, Some(true));
        assert_eq!(parsed.ocr, Some(true));

        // Verify fallback parser works even if state comment header is stripped
        let without_header: String = nix
            .lines()
            .filter(|l| !l.starts_with(STATE_COMMENT_PREFIX))
            .collect::<Vec<_>>()
            .join("\n");
        let parsed_fallback =
            VexelManagedConfig::parse_nix(&without_header).expect("fallback parse");
        assert_eq!(parsed_fallback, parsed);
    }

    #[test]
    fn rejects_invalid_package_attributes_and_themes() {
        let mut cfg = VexelManagedConfig::default();
        assert!(cfg.add_package("vlc; rm -rf /").is_err());
        assert!(validate_managed_theme("unknown-theme").is_err());
    }

    #[test]
    fn pristine_detection_accepts_rendered_and_placeholder_only() {
        let placeholder = "# Reserved for declarative GUI overrides from vexel-settings and vexel-store.\n{ ... }:\n{\n}\n";
        assert!(is_managed_nix_pristine(placeholder));
        let cfg = VexelManagedConfig {
            snapshots: Some(true),
            packages: vec!["vlc".into()],
            ..Default::default()
        };
        let rendered = cfg.to_nix_string().unwrap();
        assert!(is_managed_nix_pristine(&rendered));
        let edited = rendered.replace("    vlc\n", "    vlc\n    gimp\n");
        assert!(!is_managed_nix_pristine(&edited));
        assert!(!is_managed_nix_pristine(
            "{ ... }:\n{\n  services.foo.enable = true;\n}\n"
        ));
    }

    #[test]
    fn merge_keeps_concurrent_package_additions() {
        let base = VexelManagedConfig {
            packages: vec!["vlc".into()],
            ..Default::default()
        };
        let mut edited = base.clone();
        edited.snapshots = Some(true);
        let current = VexelManagedConfig {
            packages: vec!["gimp".into(), "vlc".into()],
            profile_dev: Some(true),
            ..Default::default()
        };
        let merged = edited.merged_onto(&base, &current);
        assert_eq!(merged.snapshots, Some(true));
        assert_eq!(merged.profile_dev, Some(true));
        assert_eq!(merged.packages, vec!["gimp", "vlc"]);

        let mut removed = base.clone();
        removed.remove_package("vlc");
        let merged = removed.merged_onto(&base, &current);
        assert_eq!(merged.packages, vec!["gimp"]);
    }
}
