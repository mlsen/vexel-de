//! Running a program as root through polkit.
//!
//! Only a pkexec with the setuid-root bit works: NixOS 26.11 ships a plain `pkexec` in
//! `/run/current-system/sw/bin` that fails with "pkexec must be setuid root" unless the
//! wrapper in `/run/wrappers/bin` is enabled. When no setuid pkexec exists, systemd's
//! `run0` (setuid-free, also asks through the polkit agent) is used instead.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const PKEXEC_CANDIDATES: &[&str] = &["/run/wrappers/bin/pkexec", "/usr/bin/pkexec", "/bin/pkexec"];
const RUN0_CANDIDATES: &[&str] = &["/run/current-system/sw/bin/run0", "/usr/bin/run0"];

fn is_setuid_root(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && (m.mode() & 0o4000) != 0 && m.uid() == 0)
        .unwrap_or(false)
}

fn in_path(name: &str) -> impl Iterator<Item = PathBuf> + '_ {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .map(move |d| d.join(name))
}

/// A pkexec that can actually elevate (setuid root), if there is one.
pub fn pkexec_binary() -> Option<PathBuf> {
    PKEXEC_CANDIDATES
        .iter()
        .map(PathBuf::from)
        .chain(in_path("pkexec"))
        .find(|p| is_setuid_root(p))
}

/// systemd's `run0`, if installed.
pub fn run0_binary() -> Option<PathBuf> {
    RUN0_CANDIDATES
        .iter()
        .map(PathBuf::from)
        .chain(in_path("run0"))
        .find(|p| p.is_file())
}

pub fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// A command that runs `program` as root: directly when already root, else through a setuid
/// pkexec, else through run0. Arguments for `program` are appended by the caller. `None` when
/// neither elevator exists.
pub fn privileged_command(program: &str) -> Option<Command> {
    if is_root() {
        return Some(Command::new(program));
    }
    if let Some(pkexec) = pkexec_binary() {
        let mut c = Command::new(pkexec);
        c.arg(program);
        return Some(c);
    }
    let mut c = Command::new(run0_binary()?);
    // `--background=` keeps run0 from tinting a terminal; `--` ends run0's own options.
    c.args(["--background=", "--", program]);
    Some(c)
}

/// Error text for when [`privileged_command`] returned `None`.
pub const NO_ELEVATOR: &str = "Neither a setuid pkexec nor run0 is available";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_pkexec_is_not_accepted() {
        let dir = std::env::temp_dir().join(format!("vexel-priv-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("pkexec");
        std::fs::write(&fake, "#!/bin/sh\n").unwrap();
        assert!(!is_setuid_root(&fake));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
