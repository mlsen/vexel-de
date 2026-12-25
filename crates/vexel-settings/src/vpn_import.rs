//! Importing VPN profiles: WireGuard `.conf` and OpenVPN `.ovpn` files, through `nmcli
//! connection import`.
//!
//! NetworkManager's OpenVPN importer refuses files the `openvpn` program takes, among them
//! every file a Sophos firewall hands out (`route remote_host … net_gateway`). So it gets a
//! cleaned-up copy. The copy also carries the certificates that lie next to the original:
//! the profile keeps working when the download folder is emptied.

use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use vexel_protocol::sys::network::{parse_added_connection_uuid, parse_saved_connections};
use vexel_protocol::sys::run_cmd_timeout;

/// Certificates included, a profile has a few kilobytes.
const MAX_SIZE: u64 = 1024 * 1024;
/// How the files NetworkManager's importer writes for our profiles begin, certificates and
/// private key; see [`own_certificate`].
const FILE_PREFIX: &str = "vexel-vpn-";
/// What OpenVPN 2.6 offers without `data-ciphers`.
const DEFAULT_CIPHERS: &str = "AES-256-GCM:AES-128-GCM:CHACHA20-POLY1305";
const NMCLI_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    pub uuid: String,
    pub name: String,
    /// OpenVPN profiles may want a login before they can connect.
    pub openvpn: bool,
    /// What the file asks for and the profile does not do.
    pub notes: Vec<String>,
}

fn msg(key: &str) -> String {
    vexel_i18n::t(&format!("settings.vpn.{key}"))
}

fn msg_with(key: &str, name: &str, value: &str) -> String {
    vexel_i18n::tf(&format!("settings.vpn.{key}"), &[(name, value)])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    OpenVpn,
    WireGuard,
}

/// By content: both kinds are found under all sorts of names.
fn detect(path: &Path, content: &str) -> Result<Kind, String> {
    let content = content.trim_start_matches('\u{feff}');
    let sophos_only = path.extension().is_some_and(|ext| {
        ["pro", "scx", "tgb"]
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(e))
    });
    let json = content.trim_start().starts_with('{')
        || content
            .trim_start()
            .strip_prefix('[')
            .is_some_and(|rest| rest.trim_start().starts_with('{'));
    if sophos_only || json {
        return Err(msg("err_sophos_file"));
    }
    let mut lines = content.lines().map(str::trim);
    if lines.clone().any(|l| l.eq_ignore_ascii_case("[interface]")) {
        return Ok(Kind::WireGuard);
    }
    let openvpn = lines.any(|l| {
        let first = l.split_whitespace().next().unwrap_or_default();
        matches!(first, "client" | "remote" | "tls-client" | "<connection>")
    });
    openvpn
        .then_some(Kind::OpenVpn)
        .ok_or_else(|| msg("err_unknown_file"))
}

fn read_limited(path: &Path) -> Result<Vec<u8>, String> {
    let failed = |e: std::io::Error| {
        let name = path.file_name().unwrap_or(path.as_os_str());
        let detail = format!("{}: {e}", name.to_string_lossy());
        msg_with("err_read", "detail", &detail)
    };
    // Not a pipe or a device, which could block for good.
    if !std::fs::metadata(path).map_err(failed)?.is_file() {
        return Err(msg("err_unknown_file"));
    }
    let file = std::fs::File::open(path).map_err(failed)?;
    let mut data = Vec::new();
    file.take(MAX_SIZE + 1)
        .read_to_end(&mut data)
        .map_err(failed)?;
    if data.len() as u64 > MAX_SIZE {
        return Err(msg("err_unknown_file"));
    }
    Ok(data)
}

fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .chain(&[0, 0])
            .take(3)
            .fold(0u32, |n, &b| n << 8 | u32::from(b));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Words of an OpenVPN option line: blanks separate, quotes group, `#` and `;` start a
/// comment at the beginning of a word.
fn words(line: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('\''), c) => word.get_or_insert_default().push(c),
            (_, '\\') => word.get_or_insert_default().extend(chars.next()),
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '"' | '\'') => {
                word.get_or_insert_default();
                quote = Some(c);
            }
            (None, '#' | ';') if word.is_none() => break,
            (None, c) if c.is_whitespace() => out.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    out
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Cleaned {
    text: String,
    notes: Vec<String>,
    /// Only traffic for the networks the server names goes through the tunnel.
    split: bool,
    /// The private key is locked with a password.
    locked_key: bool,
}

/// `route` as NetworkManager takes it. `Ok(None)` drops the line; an error is a route
/// around the tunnel, which a profile cannot express.
fn clean_route(args: &[String]) -> Result<Option<String>, ()> {
    let Some(network) = args.first() else {
        return Ok(None);
    };
    // The way to the VPN server itself: NetworkManager sets that route on its own.
    if network == "remote_host" {
        return Ok(None);
    }
    let arg = |i: usize| args.get(i).map(String::as_str).filter(|a| *a != "default");
    let gateway = arg(2).filter(|a| *a != "vpn_gateway");
    if network == "net_gateway" || network == "vpn_gateway" || gateway == Some("net_gateway") {
        return Err(());
    }
    let mut line = format!("route {network} {}", arg(1).unwrap_or("255.255.255.255"));
    if let Some(gateway) = gateway {
        line += &format!(" {gateway}");
        if let Some(metric) = arg(3) {
            line += &format!(" {metric}");
        }
    }
    Ok(Some(line))
}

/// Rewrites an OpenVPN file so that NetworkManager's importer takes it. Files it refers to
/// are looked for in `dir` and end up in the text.
fn clean_openvpn(content: &str, dir: &Path) -> Result<Cleaned, String> {
    let mut out = Cleaned::default();
    // The limit on the profile alone does not cover files it references. Count
    // each inclusion, even when several options name the same file.
    let mut remaining = MAX_SIZE;
    let mut sophos = false;
    let mut redirect = false;
    let mut bypass_routes = 0;
    let mut cipher: Option<String> = None;
    let mut fallback = false;
    let mut data_ciphers = false;
    let mut block: Option<(String, bool)> = None;

    for line in content.trim_start_matches('\u{feff}').lines() {
        let line = line.trim_end();
        let trimmed = line.trim();
        if let Some((end, keep)) = &block {
            if *keep {
                out.text += line;
                out.text.push('\n');
            }
            if trimmed == end {
                block = None;
            }
            continue;
        }
        if let Some(tag) = trimmed.strip_prefix('<').and_then(|t| t.strip_suffix('>')) {
            // `<connection>` groups options, they are read like any others.
            if tag == "connection" || tag == "/connection" {
                continue;
            }
            // A login inside the file: it is asked for, not taken from a downloaded file.
            let login = tag == "auth-user-pass";
            out.text += if login { "auth-user-pass" } else { trimmed };
            out.text.push('\n');
            block = Some((format!("</{tag}>"), !login));
            continue;
        }
        // Settings for Sophos' own client, commented out for everyone else's.
        if let Some(comment) = trimmed.strip_prefix([';', '#']) {
            sophos |= ["can_save", "otp ", "run_logon_script", "auto_connect"]
                .iter()
                .any(|s| comment.trim_start().starts_with(s));
            continue;
        }
        let words = words(trimmed);
        let Some((option, args)) = words.split_first() else {
            continue;
        };
        match option.as_str() {
            "route" => {
                sophos |= args.first().is_some_and(|a| a == "remote_host");
                match clean_route(args) {
                    Ok(Some(route)) => {
                        out.text += &route;
                        out.text.push('\n');
                    }
                    Ok(None) => {}
                    Err(()) => bypass_routes += 1,
                }
                continue;
            }
            "ca" | "cert" | "key" | "pkcs12" | "extra-certs" | "tls-auth" | "tls-crypt"
            | "tls-crypt-v2" | "secret" | "crl-verify" => {
                let Some(file) = args.first() else { continue };
                // The older way to say that the block follows.
                if file != "[inline]" {
                    let data = read_limited(&dir.join(file))?;
                    remaining = remaining
                        .checked_sub(data.len() as u64)
                        .ok_or_else(|| msg("err_unknown_file"))?;
                    let body = if option == "pkcs12" {
                        base64(&data)
                    } else {
                        String::from_utf8(data).map_err(|_| msg("err_unknown_file"))?
                    };
                    out.text += &format!("<{option}>\n{}\n</{option}>\n", body.trim_end());
                }
                if let (Some(direction), "tls-auth" | "secret") = (args.get(1), option.as_str()) {
                    out.text += &format!("key-direction {direction}\n");
                }
                continue;
            }
            "auth-user-pass" => {
                out.text += "auth-user-pass\n";
                continue;
            }
            "static-challenge" if out.notes.is_empty() => {
                out.notes.push(msg("note_static_challenge"))
            }
            "redirect-gateway" | "redirect-private" => redirect |= option == "redirect-gateway",
            "cipher" => cipher = args.first().cloned(),
            "data-ciphers-fallback" => fallback = true,
            "data-ciphers" | "ncp-ciphers" => data_ciphers = true,
            _ => {}
        }
        out.text += trimmed;
        out.text.push('\n');
    }
    // OpenVPN no longer offers the server what stands in `cipher`, and older firewalls take
    // nothing else.
    if let Some(cipher) = cipher {
        if !data_ciphers {
            out.text += &format!("data-ciphers {DEFAULT_CIPHERS}:{cipher}\n");
        }
        if !fallback {
            out.text += &format!("data-ciphers-fallback {cipher}\n");
        }
    }
    // The importer looks for this itself, but before it has written the key to its file.
    out.locked_key = [
        "<pkcs12>",
        "BEGIN ENCRYPTED PRIVATE KEY",
        "Proc-Type: 4,ENCRYPTED",
    ]
    .iter()
    .any(|mark| out.text.contains(mark));
    if bypass_routes > 0 {
        let count = bypass_routes.to_string();
        out.notes
            .push(msg_with("note_bypass_routes", "count", &count));
    }
    // Elsewhere the server decides, and does not tell NetworkManager. Commercial providers
    // take everything, and traffic past the tunnel would go unnoticed there. Company
    // firewalls usually name their networks, and the Internet would be gone here.
    out.split = sophos && !redirect;
    Ok(out)
}

fn random_hex() -> Result<String, String> {
    let mut bytes = [0u8; 8];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| format!("/dev/urandom: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The importer makes the file's name the name of the network interface.
fn interface_name(stem: &str, taken: impl Fn(&str) -> bool, random: &str) -> String {
    let valid = !stem.is_empty()
        && stem.len() <= 15
        && !stem.starts_with(['.', '-'])
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b));
    if valid && !taken(stem) {
        stem.to_string()
    } else {
        format!("wg-{}", &random[..8])
    }
}

fn free_name(wanted: &str, taken: &[String]) -> String {
    let mut name = wanted.to_string();
    let mut n = 2;
    while taken.contains(&name) {
        name = format!("{wanted} ({n})");
        n += 1;
    }
    name
}

/// A directory only this user can look into, removed with all its content: the copy in it
/// holds private keys.
struct TempDir(PathBuf);

impl TempDir {
    fn new(random: &str) -> std::io::Result<Self> {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|d| !d.is_empty())
            .map_or_else(std::env::temp_dir, PathBuf::from);
        let dir = base.join(format!("{FILE_PREFIX}{random}"));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn nmcli(program: &str, args: &[&str]) -> Result<String, String> {
    let Some(out) = run_cmd_timeout(program, args, NMCLI_TIMEOUT) else {
        return Err(vexel_i18n::t("settings.network.nm_unavailable"));
    };
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(import_error(&String::from_utf8_lossy(&out.stderr)))
}

/// nmcli's reason without the name of our temporary file.
fn import_error(stderr: &str) -> String {
    let text = stderr.trim();
    if text.contains("failed to find VPN plugin") || text.contains("failed to load VPN plugin") {
        return msg("err_no_openvpn");
    }
    let text = match text.split_once("failed to import '") {
        Some((_, rest)) => rest.split_once("': ").map_or(rest, |(_, reason)| reason),
        None => text.strip_prefix("Error: ").unwrap_or(text),
    };
    msg_with("err_import", "detail", text.trim_end_matches('.'))
}

pub fn import(path: &Path) -> Result<Imported, String> {
    import_using("nmcli", path)
}

fn import_using(program: &str, path: &Path) -> Result<Imported, String> {
    let content = String::from_utf8(read_limited(path)?).map_err(|_| msg("err_unknown_file"))?;
    let kind = detect(path, &content)?;
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "VPN".into());
    let random = random_hex()?;
    let (cleaned, file_name) = match kind {
        Kind::OpenVpn => (
            clean_openvpn(&content, path.parent().unwrap_or(Path::new("/")))?,
            // The certificates are stored under this name: a profile must never overwrite
            // those of another one.
            format!("{FILE_PREFIX}{random}.ovpn"),
        ),
        Kind::WireGuard => {
            let taken = |name: &str| Path::new("/sys/class/net").join(name).exists();
            let text = content.trim_start_matches('\u{feff}').to_string();
            (
                Cleaned {
                    text,
                    ..Default::default()
                },
                format!("{}.conf", interface_name(&stem, taken, &random)),
            )
        }
    };

    let names: Vec<String> = nmcli(
        program,
        &["-t", "-f", "NAME,UUID,TYPE,DEVICE", "connection", "show"],
    )
    .map(|out| parse_saved_connections(&out))?
    .into_iter()
    .map(|c| c.name)
    .collect();
    let name = free_name(&stem, &names);

    let failed = |e: std::io::Error| msg_with("err_read", "detail", &e.to_string());
    let dir = TempDir::new(&random).map_err(failed)?;
    let copy = dir.0.join(file_name);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&copy)
        .and_then(|mut f| f.write_all(cleaned.text.as_bytes()))
        .map_err(failed)?;
    let kind_name = match kind {
        Kind::OpenVpn => "openvpn",
        Kind::WireGuard => "wireguard",
    };
    let copy = copy.to_string_lossy();
    let added = nmcli(
        program,
        &["connection", "import", "type", kind_name, "file", &copy],
    )?;
    let uuid = parse_added_connection_uuid(&added)
        .ok_or_else(|| msg_with("err_import", "detail", added.trim()))?;

    let mut modify = vec![
        "connection",
        "modify",
        "uuid",
        &uuid,
        "connection.id",
        &name,
    ];
    if kind == Kind::WireGuard {
        modify.extend(["connection.autoconnect", "no"]);
    }
    if cleaned.split {
        modify.extend(["ipv4.never-default", "yes", "ipv6.never-default", "yes"]);
    }
    if cleaned.locked_key {
        // Ask for it (NM_SETTING_SECRET_FLAG_NOT_SAVED).
        modify.extend(["+vpn.data", "cert-pass-flags=2"]);
    }
    if let Err(e) = nmcli(program, &modify) {
        let _ = nmcli(program, &["connection", "delete", "uuid", &uuid]);
        return Err(e);
    }
    if kind == Kind::WireGuard {
        // NetworkManager brings a new WireGuard profile up at once; importing is not
        // connecting. An error means that it was not up.
        let _ = nmcli(program, &["connection", "down", "uuid", &uuid]);
    }
    Ok(Imported {
        uuid,
        name,
        openvpn: kind == Kind::OpenVpn,
        notes: cleaned.notes,
    })
}

/// Whether NetworkManager's importer wrote `path` for a profile imported here. Such a file
/// belongs to that one profile and goes with it.
pub fn own_certificate(path: &Path) -> bool {
    let named = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(FILE_PREFIX) && n.ends_with(".pem"));
    named
        && path.is_absolute()
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|dir| dir == "nm-openvpn")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The layout Sophos firewalls hand out.
    const SOPHOS: &str = "client\r\ndev tun\r\nproto tcp\r\n\
        verify-x509-name \"C=DE, O=Firma GmbH, CN=SophosApplianceCertificate_X1\"\r\n\
        route remote_host 255.255.255.255 net_gateway\r\nresolv-retry infinite\r\nnobind\r\n\
        persist-key\r\npersist-tun\r\n<ca>\r\n-----BEGIN CERTIFICATE-----\r\n;AAAA\r\n\
        -----END CERTIFICATE-----\r\n</ca>\r\nauth-user-pass\r\ncipher AES-128-CBC\r\n\
        auth SHA256\r\ncomp-lzo no\r\n;can_save no\r\n;otp no\r\n;run_logon_script no\r\n\
        ;auto_connect \r\nroute-delay 4\r\nverb 3\r\nreneg-sec 0\r\n\
        remote vpn.example.com 8443\r\n";

    fn clean(text: &str) -> Cleaned {
        clean_openvpn(text, Path::new("/nonexistent")).expect("cleaned")
    }

    #[test]
    fn a_sophos_file_loses_only_what_networkmanager_refuses() {
        let cleaned = clean(SOPHOS);
        assert!(cleaned.split, "the firewall names its networks");
        assert!(cleaned.notes.is_empty(), "{:?}", cleaned.notes);
        let lines: Vec<&str> = cleaned.text.lines().collect();
        assert!(!cleaned.text.contains("remote_host") && !cleaned.text.contains('\r'));
        for kept in [
            "verify-x509-name \"C=DE, O=Firma GmbH, CN=SophosApplianceCertificate_X1\"",
            ";AAAA",
            "auth-user-pass",
            "remote vpn.example.com 8443",
            "data-ciphers AES-256-GCM:AES-128-GCM:CHACHA20-POLY1305:AES-128-CBC",
            "data-ciphers-fallback AES-128-CBC",
        ] {
            assert!(lines.contains(&kept), "{kept}: {}", cleaned.text);
        }
        assert!(!clean(&format!("{SOPHOS}redirect-gateway def1\n")).split);
        assert!(!clean("client\nremote vpn.example.com\n").split);
    }

    #[test]
    fn routes_are_put_in_the_form_networkmanager_reads() {
        let route = |line: &str| {
            let words = words(line);
            clean_route(&words[1..])
        };
        let ok = |s: &str| Ok(Some(s.to_string()));
        assert_eq!(
            route("route 10.0.0.0 255.0.0.0 vpn_gateway 5"),
            ok("route 10.0.0.0 255.0.0.0")
        );
        assert_eq!(
            route("route 10.1.2.3"),
            ok("route 10.1.2.3 255.255.255.255")
        );
        assert_eq!(
            route("route 10.0.0.0 255.0.0.0 10.8.0.1 7"),
            ok("route 10.0.0.0 255.0.0.0 10.8.0.1 7")
        );
        assert_eq!(route("route 192.168.0.0 255.255.0.0 net_gateway"), Err(()));
        let cleaned = clean("client\nroute 192.168.0.0 255.255.0.0 net_gateway\n");
        assert_eq!(cleaned.notes.len(), 1);
        assert_eq!(cleaned.text, "client\n");
    }

    #[test]
    fn option_lines_are_split_like_openvpn_does() {
        assert_eq!(words("remote a 1194 # office"), ["remote", "a", "1194"]);
        assert_eq!(words(r#"ca "my ca.crt" 1"#), ["ca", "my ca.crt", "1"]);
        assert_eq!(words(r"ca my\ ca.crt"), ["ca", "my ca.crt"]);
        assert_eq!(words(r"key 'a\b'"), ["key", r"a\b"]);
        assert_eq!(words(r#"x """#), ["x", ""]);
        assert!(words("; comment").is_empty());
        assert_eq!(words("push a#b"), ["push", "a#b"]);
    }

    #[test]
    fn files_next_to_the_profile_become_part_of_it() {
        let dir = TempDir::new(&random_hex().unwrap()).unwrap();
        std::fs::write(dir.0.join("my ca.crt"), "CERT\n").unwrap();
        std::fs::write(dir.0.join("ta.key"), "TA").unwrap();
        std::fs::write(dir.0.join("me.p12"), [0u8, 255, 16, 7]).unwrap();
        let text = "client\nca \"my ca.crt\"\ntls-auth ta.key 1\npkcs12 me.p12\n\
                    auth-user-pass login.txt\n<auth-user-pass>\nme\nsecret\n</auth-user-pass>\n";
        let cleaned = clean_openvpn(text, &dir.0).expect("cleaned");
        assert_eq!(
            cleaned.text,
            "client\n<ca>\nCERT\n</ca>\n<tls-auth>\nTA\n</tls-auth>\nkey-direction 1\n\
             <pkcs12>\nAP8QBw==\n</pkcs12>\nauth-user-pass\nauth-user-pass\n"
        );
        let missing = clean_openvpn("client\nca nope.crt\n", &dir.0).unwrap_err();
        assert!(missing.contains("nope.crt"), "{missing}");
        // The legacy marker for a block that follows is no file.
        let inline = clean("client\nca [inline]\n<ca>\nX\n</ca>\n");
        assert_eq!(inline.text, "client\n<ca>\nX\n</ca>\n");
    }

    #[test]
    fn included_files_share_one_size_limit() {
        let dir = TempDir::new(&random_hex().unwrap()).unwrap();
        std::fs::write(
            dir.0.join("large.crt"),
            vec![b'X'; MAX_SIZE as usize / 2 + 1],
        )
        .unwrap();
        assert!(clean_openvpn("client\nca large.crt\n", &dir.0).is_ok());
        assert!(clean_openvpn("client\nca large.crt\ncert large.crt\n", &dir.0).is_err());
    }

    #[test]
    fn a_locked_key_is_noticed() {
        let key = |body: &str| clean(&format!("client\n<key>\n{body}\n</key>\n")).locked_key;
        assert!(key("-----BEGIN ENCRYPTED PRIVATE KEY-----"));
        assert!(key(
            "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED"
        ));
        assert!(!key("-----BEGIN PRIVATE KEY-----"));
        assert!(clean("client\n<pkcs12>\nAA==\n</pkcs12>\n").locked_key);
    }

    #[test]
    fn base64_pads_like_everyone_else() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn the_kind_is_told_by_the_content() {
        let kind = |name: &str, text: &str| detect(Path::new(name), text);
        assert_eq!(kind("firma.ovpn", SOPHOS), Ok(Kind::OpenVpn));
        assert_eq!(
            kind("x.conf", "\u{feff}[Interface]\r\n"),
            Ok(Kind::WireGuard)
        );
        assert_eq!(kind("x.ovpn", "\u{feff}client\n"), Ok(Kind::OpenVpn));
        assert_eq!(
            kind("x.conf", "# Büro\n[Interface]\nPrivateKey = a\n"),
            Ok(Kind::WireGuard)
        );
        assert_eq!(kind("x.conf", "remote a 1194\n"), Ok(Kind::OpenVpn));
        let sophos = Err(msg("err_sophos_file"));
        assert_eq!(kind("x.pro", "[ {\"gateway\": \"a\"} ]"), sophos);
        assert_eq!(kind("x.json", "[\n{\"gateway\": \"a\"}]"), sophos);
        assert_eq!(kind("x.scx", "remote a"), sophos);
        assert_eq!(kind("x.txt", "hallo"), Err(msg("err_unknown_file")));
    }

    #[test]
    fn names_do_not_clash() {
        assert_eq!(interface_name("buero", |_| false, "0123456789"), "buero");
        for bad in ["", "Büro", "ein-zu-langer-name", "a b", "-x"] {
            assert_eq!(interface_name(bad, |_| false, "0123456789"), "wg-01234567");
        }
        assert_eq!(interface_name("wg0", |_| true, "0123456789"), "wg-01234567");
        let taken = ["Firma".to_string(), "Firma (2)".to_string()];
        assert_eq!(free_name("Firma", &taken), "Firma (3)");
        assert_eq!(free_name("Büro", &taken), "Büro");
    }

    #[test]
    fn only_files_written_for_an_import_go_with_the_profile() {
        let own = |p: &str| own_certificate(Path::new(p));
        let dir = "/home/a/.local/share/networkmanagement/certificates/nm-openvpn";
        assert!(own(&format!("{dir}/vexel-vpn-0123-ca.pem")));
        assert!(!own(&format!("{dir}/firma-ca.pem")));
        assert!(!own("/home/a/vexel-vpn-0123-ca.pem"));
        assert!(!own("nm-openvpn/vexel-vpn-0123-ca.pem"));
    }

    #[test]
    fn errors_do_not_name_the_temporary_file() {
        let text = import_error(
            "Error: failed to import '/run/user/1000/vexel-vpn-1/x.ovpn': configuration \
             error: invalid 1st argument to “route” (line 6).\n",
        );
        assert!(!text.contains("/run/user"), "{text}");
        assert!(text.contains("(line 6)"), "{text}");
        assert_eq!(
            import_error("Error: failed to find VPN plugin for openvpn."),
            msg("err_no_openvpn")
        );
    }

    /// A stand-in for nmcli that writes down what it is called with.
    #[test]
    fn an_import_sets_the_name_and_leaves_nothing_behind() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new(&random_hex().unwrap()).unwrap();
        let log = dir.0.join("log");
        let fake = dir.0.join("nmcli");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{0}'\ncase \"$*\" in\n\
                 *import*) for f; do :; done; stat -c '%a %n' \"$f\" >> '{0}'\n\
                 echo \"Connection 'x' (01234567-89ab-cdef-0123-456789abcdef) successfully added.\";;\n\
                 *show*) echo 'Firma:u:vpn:';;\nesac\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let file = dir.0.join("Firma.ovpn");
        std::fs::write(&file, SOPHOS).unwrap();

        let done = import_using(&fake.to_string_lossy(), &file).expect("imported");
        assert_eq!(done.name, "Firma (2)");
        assert!(done.openvpn && done.notes.is_empty());
        let log = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 4, "{log}");
        let copy = lines[2].strip_prefix("600 ").expect("only for this user");
        assert!(!Path::new(copy).parent().unwrap().exists());
        assert_eq!(
            lines[3],
            "connection modify uuid 01234567-89ab-cdef-0123-456789abcdef connection.id \
             Firma (2) ipv4.never-default yes ipv6.never-default yes"
        );
    }
}
