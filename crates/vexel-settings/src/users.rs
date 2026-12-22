//! Local user accounts for the Users page.
//!
//! Accounts are read straight from `/etc/passwd` and `/etc/group`; changes go through
//! AccountsService (`org.freedesktop.Accounts`) on the system bus. AccountsService does its
//! own polkit checks (changing your own password asks for that password, everything else for
//! an administrator's), which the vexel-polkit agent answers, so this process never runs
//! anything as root. On NixOS AccountsService is built with `wheel` as its admin group.

use std::collections::HashSet;
use std::fs;

use sha_crypt::{CustomizedPasswordHasher, Params, ShaCrypt};
use zbus::blocking::{Connection, Proxy};
use zbus::proxy::MethodFlags;
use zbus::zvariant::OwnedObjectPath;

const ACCOUNTS_DEST: &str = "org.freedesktop.Accounts";
const ACCOUNTS_PATH: &str = "/org/freedesktop/Accounts";
const ACCOUNTS_IFACE: &str = "org.freedesktop.Accounts";
const USER_IFACE: &str = "org.freedesktop.Accounts.User";
/// NixOS records the users that `users.users` declares here; it recreates them (and their
/// groups) on every rebuild, so the page doesn't offer to delete or demote them.
const DECLARATIVE_USERS_FILE: &str = "/var/lib/nixos/declarative-users";
const ADMIN_GROUP: &str = "wheel";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalUser {
    pub name: String,
    pub uid: u32,
    pub real_name: String,
    pub admin: bool,
    /// The user running this Settings window.
    pub is_self: bool,
    /// Declared in the NixOS configuration (`users.users`).
    pub declared: bool,
}

impl LocalUser {
    /// Two-letter avatar initials from the real name, else the login name.
    pub fn initials(&self) -> String {
        let src = if self.real_name.trim().is_empty() {
            &self.name
        } else {
            &self.real_name
        };
        let mut words = src.split_whitespace();
        let first = words.next().and_then(|w| w.chars().next());
        let last = words.last().and_then(|w| w.chars().next());
        match (first, last) {
            (Some(a), Some(b)) => format!("{a}{b}").to_uppercase(),
            (Some(_), None) => src.chars().take(2).collect::<String>().to_uppercase(),
            _ => "?".into(),
        }
    }

    pub fn display_name(&self) -> &str {
        if self.real_name.trim().is_empty() {
            &self.name
        } else {
            &self.real_name
        }
    }
}

/// Login accounts of people: UIDs 1000–59999 with a login shell (skips Nix build users,
/// which sit at 30000+ with `nologin`).
pub fn parse_users(passwd: &str, group: &str, declared: &str, me: &str) -> Vec<LocalUser> {
    let declared: HashSet<&str> = declared.split_whitespace().collect();
    let (admin_gid, admin_members): (Option<u32>, HashSet<&str>) = group
        .lines()
        .find_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            (f.len() >= 4 && f[0] == ADMIN_GROUP).then(|| {
                (
                    f[2].parse().ok(),
                    f[3].split(',').filter(|m| !m.is_empty()).collect(),
                )
            })
        })
        .unwrap_or_default();

    let mut users: Vec<LocalUser> = passwd
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() < 7 {
                return None;
            }
            let uid: u32 = f[2].parse().ok()?;
            let gid: u32 = f[3].parse().ok()?;
            let shell = f[6].trim();
            if !(1000..60000).contains(&uid)
                || shell.ends_with("nologin")
                || shell.ends_with("/false")
            {
                return None;
            }
            let name = f[0].to_string();
            Some(LocalUser {
                admin: admin_members.contains(f[0]) || admin_gid == Some(gid),
                is_self: f[0] == me,
                declared: declared.contains(f[0]),
                real_name: f[4].split(',').next().unwrap_or("").trim().to_string(),
                uid,
                name,
            })
        })
        .collect();
    // You first, then by name.
    users.sort_by(|a, b| b.is_self.cmp(&a.is_self).then(a.name.cmp(&b.name)));
    users
}

/// `user` is the only administrator left: deleting or demoting it would leave nobody who
/// can install software, manage accounts or apply system changes.
pub fn is_last_admin(users: &[LocalUser], user: &LocalUser) -> bool {
    user.admin && users.iter().filter(|u| u.admin).count() <= 1
}

pub fn list_users() -> Vec<LocalUser> {
    let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
    let group = fs::read_to_string("/etc/group").unwrap_or_default();
    let declared = fs::read_to_string(DECLARATIVE_USERS_FILE).unwrap_or_default();
    parse_users(&passwd, &group, &declared, &current_user_name())
}

pub fn current_user_name() -> String {
    // SAFETY: getuid never fails; getpwuid returns a pointer into static storage or null.
    let pw = unsafe { libc::getpwuid(libc::getuid()) };
    if !pw.is_null() {
        // SAFETY: pw is non-null and pw_name is a NUL-terminated C string.
        let name = unsafe { std::ffi::CStr::from_ptr((*pw).pw_name) };
        if let Ok(s) = name.to_str() {
            return s.to_string();
        }
    }
    std::env::var("USER").unwrap_or_default()
}

/// Same rule as shadow's `useradd` default (`NAME_REGEX`), without the trailing `$`.
pub fn validate_username(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let ok_first = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_');
    let ok_rest = name
        .chars()
        .skip(1)
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !ok_first || !ok_rest || name.len() > 32 {
        return Err(vexel_i18n::t("settings.users.err_username"));
    }
    Ok(())
}

pub fn validate_real_name(name: &str) -> Result<(), String> {
    if name.chars().any(|c| c == ':' || c == ',' || c.is_control()) || name.len() > 128 {
        return Err(vexel_i18n::t("settings.users.err_real_name"));
    }
    Ok(())
}

pub fn validate_new_password(pw: &str, confirm: &str) -> Result<(), String> {
    if pw.is_empty() {
        return Err(vexel_i18n::t("settings.users.err_pw_empty"));
    }
    if pw != confirm {
        return Err(vexel_i18n::t("settings.users.err_pw_mismatch"));
    }
    Ok(())
}

fn crypt_password(pw: &str) -> Result<String, String> {
    use std::io::Read;
    // 12 random bytes encode to the 16 salt characters SHA-512-crypt allows. A longer salt
    // gets cut to 16 by libxcrypt, so the hash would never match, and shadow's
    // `chpasswd -e` (which AccountsService runs) rejects it outright.
    let mut salt = [0u8; 12];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut salt))
        .map_err(|e| format!("reading /dev/urandom: {e}"))?;
    crypt_password_with_salt(pw, &salt)
}

fn crypt_password_with_salt(pw: &str, salt: &[u8; 12]) -> Result<String, String> {
    ShaCrypt::SHA512
        .hash_password_customized(pw.as_bytes(), salt, None, None, Params::RECOMMENDED)
        .map(|h| h.as_str().to_string())
        .map_err(|e| format!("password hashing failed: {e}"))
}

/// A change to apply through AccountsService.
#[derive(Debug, Clone)]
pub enum UserOp {
    Create {
        name: String,
        real_name: String,
        admin: bool,
        password: String,
    },
    SetPassword {
        name: String,
        password: String,
    },
    SetRealName {
        name: String,
        real_name: String,
    },
    SetAdmin {
        name: String,
        admin: bool,
    },
    Delete {
        uid: u32,
        remove_files: bool,
    },
}

/// Runs `op` on the calling (worker) thread; blocks while polkit asks for a password.
pub fn run_op(op: &UserOp) -> Result<(), String> {
    let conn = Connection::system().map_err(|e| format!("system bus: {e}"))?;
    let accounts =
        Proxy::new(&conn, ACCOUNTS_DEST, ACCOUNTS_PATH, ACCOUNTS_IFACE).map_err(dbus_err)?;
    let user = |name: &str| -> Result<Proxy<'_>, String> {
        let path: OwnedObjectPath = accounts
            .call("FindUserByName", &(name,))
            .map_err(dbus_err)?;
        Proxy::new(&conn, ACCOUNTS_DEST, path, USER_IFACE).map_err(dbus_err)
    };
    match op {
        UserOp::Create {
            name,
            real_name,
            admin,
            password,
        } => {
            validate_username(name)?;
            validate_real_name(real_name)?;
            let crypted = crypt_password(password)?;
            let path: OwnedObjectPath = call_auth(
                &accounts,
                "CreateUser",
                &(name.as_str(), real_name.as_str(), i32::from(*admin)),
            )?;
            let new_user = Proxy::new(&conn, ACCOUNTS_DEST, path, USER_IFACE).map_err(dbus_err)?;
            let set = call_auth::<()>(&new_user, "SetPassword", &(crypted.as_str(), ""));
            if set.is_err() {
                // Don't leave a locked account behind that blocks a retry with the same name.
                if let Ok(uid) = new_user.get_property::<u64>("Uid") {
                    let _ = call_auth::<()>(&accounts, "DeleteUser", &(uid as i64, true));
                }
            }
            set
        }
        UserOp::SetPassword { name, password } => {
            let crypted = crypt_password(password)?;
            call_auth::<()>(&user(name)?, "SetPassword", &(crypted.as_str(), ""))
        }
        UserOp::SetRealName { name, real_name } => {
            validate_real_name(real_name)?;
            call_auth::<()>(&user(name)?, "SetRealName", &(real_name.as_str(),))
        }
        UserOp::SetAdmin { name, admin } => {
            call_auth::<()>(&user(name)?, "SetAccountType", &(i32::from(*admin),))
        }
        UserOp::Delete { uid, remove_files } => {
            call_auth::<()>(&accounts, "DeleteUser", &(i64::from(*uid), *remove_files))
        }
    }
}

/// A method call that lets polkit show its password prompt instead of failing outright.
fn call_auth<R>(
    proxy: &Proxy<'_>,
    method: &str,
    body: &(impl serde::Serialize + zbus::zvariant::DynamicType),
) -> Result<R, String>
where
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    proxy
        .call_with_flags::<_, _, R>(method, MethodFlags::AllowInteractiveAuth.into(), body)
        .map_err(dbus_err)?
        .ok_or_else(|| format!("{method}: no reply"))
}

fn dbus_err(e: zbus::Error) -> String {
    match &e {
        zbus::Error::MethodError(name, msg, _) => {
            let name = name.as_str();
            if name.ends_with("PermissionDenied") || name.ends_with("AccessDenied") {
                vexel_i18n::t("settings.users.err_denied")
            } else if name == "org.freedesktop.DBus.Error.ServiceUnknown"
                || name == "org.freedesktop.DBus.Error.NameHasNoOwner"
            {
                vexel_i18n::t("settings.users.err_no_service")
            } else {
                msg.clone().unwrap_or_else(|| name.to_string())
            }
        }
        _ => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFERENCE_HASH_FOR_ZERO_SALT: &str =
        "................$phHK6B9OqzKdnsTQVkKZFnECNBVYW17kcXafhyksWPlhvHoSh2XD.AK4kltuHo3FMv.7tuzOoHe6fSXZjA.V7/";

    const PASSWD: &str = "\
root:x:0:0:System administrator:/root:/run/current-system/sw/bin/bash
ml:x:1000:100:Marius Lueck,,,:/home/ml:/run/current-system/sw/bin/fish
anna:x:1001:100::/home/anna:/run/current-system/sw/bin/bash
nixbld1:x:30001:30000:Nix build user 1:/var/empty:/run/current-system/sw/bin/nologin
greeter:x:999:999::/var/empty:/run/current-system/sw/bin/bash
gast:x:1002:1002:Gast:/home/gast:/bin/false
";
    const GROUP: &str = "\
root:x:0:
wheel:x:1:ml
users:x:100:
";

    #[test]
    fn lists_people_with_admin_and_declared_flags() {
        let users = parse_users(PASSWD, GROUP, "ml\n", "anna");
        let names: Vec<&str> = users.iter().map(|u| u.name.as_str()).collect();
        assert_eq!(
            names,
            ["anna", "ml"],
            "self first, no system/build/nologin users"
        );
        let ml = &users[1];
        assert!(ml.admin && ml.declared && !ml.is_self);
        assert_eq!(ml.real_name, "Marius Lueck");
        assert_eq!(ml.initials(), "ML");
        let anna = &users[0];
        assert!(!anna.admin && !anna.declared && anna.is_self);
        assert_eq!(anna.display_name(), "anna");
        assert_eq!(anna.initials(), "AN");
    }

    #[test]
    fn last_admin_is_recognised() {
        // anna runs Settings as a standard user; ml is the only administrator.
        let users = parse_users(PASSWD, GROUP, "", "anna");
        let ml = users.iter().find(|u| u.name == "ml").unwrap();
        let anna = users.iter().find(|u| u.name == "anna").unwrap();
        assert!(is_last_admin(&users, ml));
        assert!(!is_last_admin(&users, anna));
        let two_admins = parse_users(PASSWD, "wheel:x:1:ml,anna\n", "", "anna");
        assert!(!is_last_admin(&two_admins, &two_admins[1]));
    }

    #[test]
    fn primary_wheel_group_counts_as_admin() {
        let users = parse_users("bob:x:1005:1:Bob:/home/bob:/bin/sh\n", GROUP, "", "x");
        assert!(users[0].admin);
    }

    #[test]
    fn validates_names() {
        assert!(validate_username("anna").is_ok());
        assert!(validate_username("_svc-2").is_ok());
        for bad in ["", "Anna", "1anna", "an na", "anna:", &"a".repeat(33)] {
            assert!(validate_username(bad).is_err(), "{bad:?}");
        }
        assert!(validate_real_name("Anna Müller").is_ok());
        assert!(validate_real_name("Anna:x").is_err());
        assert!(validate_real_name("a\nb").is_err());
    }

    #[test]
    fn hashes_sha512_crypt() {
        let h = crypt_password("geheim").unwrap();
        let fields: Vec<&str> = h.split('$').collect();
        // ["", "6", "rounds=5000", salt, hash]
        assert_eq!(fields[1], "6", "{h}");
        assert_eq!(fields[3].len(), 16, "salt must be 16 chars: {h}");
        assert_ne!(h, crypt_password("geheim").unwrap(), "fresh salt each time");
    }

    /// Same digest as glibc/libxcrypt: `openssl passwd -6 -salt '................' geheim`
    /// (12 zero bytes encode to 16 dots in the crypt alphabet).
    #[test]
    fn matches_reference_crypt() {
        let h = crypt_password_with_salt("geheim", &[0u8; 12]).unwrap();
        assert_eq!(
            h,
            format!("$6$rounds=5000${}", REFERENCE_HASH_FOR_ZERO_SALT)
        );
    }
}
