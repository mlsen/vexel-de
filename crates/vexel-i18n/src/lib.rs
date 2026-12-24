use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use serde::{Deserialize, Serialize};

const EMBEDDED_EN: &str = include_str!("../locales/en.toml");
const EMBEDDED_DE: &str = include_str!("../locales/de.toml");

const BUILTIN_LOCALES: &[(&str, &str)] = &[("en", EMBEDDED_EN), ("de", EMBEDDED_DE)];

/// Metadata and regional formatting conventions for a locale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocaleMeta {
    pub code: String,
    pub name: String,
    pub english_name: String,
    pub date_format: String,
    pub short_date_format: String,
    pub long_date_format: String,
    pub time_24h: bool,
    pub decimal_sep: String,
    pub thousands_sep: String,
    /// 0 = Monday .. 6 = Sunday
    pub first_day_of_week: u8,
    pub weekdays: [String; 7],
    pub weekdays_short: [String; 7],
    pub months: [String; 12],
    pub months_short: [String; 12],
}

impl Default for LocaleMeta {
    fn default() -> Self {
        Self {
            code: "en".into(),
            name: "English".into(),
            english_name: "English".into(),
            date_format: "{year}-{month:02}-{day:02}".into(),
            short_date_format: "{month:02}/{day:02}/{year}".into(),
            long_date_format: "{weekday}, {month_name} {day}, {year}".into(),
            time_24h: true,
            decimal_sep: ".".into(),
            thousands_sep: ",".into(),
            first_day_of_week: 0,
            weekdays: [
                "Monday".into(),
                "Tuesday".into(),
                "Wednesday".into(),
                "Thursday".into(),
                "Friday".into(),
                "Saturday".into(),
                "Sunday".into(),
            ],
            weekdays_short: [
                "Mo".into(),
                "Tu".into(),
                "We".into(),
                "Th".into(),
                "Fr".into(),
                "Sa".into(),
                "Su".into(),
            ],
            months: [
                "January".into(),
                "February".into(),
                "March".into(),
                "April".into(),
                "May".into(),
                "June".into(),
                "July".into(),
                "August".into(),
                "September".into(),
                "October".into(),
                "November".into(),
                "December".into(),
            ],
            months_short: [
                "Jan".into(),
                "Feb".into(),
                "Mar".into(),
                "Apr".into(),
                "May".into(),
                "Jun".into(),
                "Jul".into(),
                "Aug".into(),
                "Sep".into(),
                "Oct".into(),
                "Nov".into(),
                "Dec".into(),
            ],
        }
    }
}

/// Lightweight summary of an available locale for settings UI, IPC, and CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocaleInfo {
    pub code: String,
    pub name: String,
    pub english_name: String,
}

#[derive(Debug, Clone)]
pub struct Catalog {
    pub meta: LocaleMeta,
    pub strings: HashMap<String, String>,
}

impl Catalog {
    pub fn from_toml_str(raw: &str) -> Result<Self, String> {
        let value: toml::Value = raw.parse().map_err(|e| format!("TOML parse error: {e}"))?;
        let table = value
            .as_table()
            .ok_or_else(|| "locale root must be a TOML table".to_string())?;

        let meta: LocaleMeta = if let Some(meta_val) = table.get("meta") {
            meta_val
                .clone()
                .try_into()
                .map_err(|e| format!("invalid [meta] table: {e}"))?
        } else {
            LocaleMeta::default()
        };

        let mut strings = HashMap::new();
        for (k, v) in table {
            if k == "meta" {
                continue;
            }
            flatten_toml(k, v, &mut strings);
        }

        Ok(Self { meta, strings })
    }

    /// Overlay another catalog on top of this one (used for user/system overrides).
    pub fn overlay(&mut self, other_raw: &str) -> Result<(), String> {
        let value: toml::Value = other_raw
            .parse()
            .map_err(|e| format!("TOML parse error: {e}"))?;
        let Some(table) = value.as_table() else {
            return Ok(());
        };
        if let Some(meta_val) = table.get("meta") {
            if let Ok(m) = meta_val.clone().try_into::<LocaleMeta>() {
                self.meta = m;
            }
        }
        for (k, v) in table {
            if k == "meta" {
                continue;
            }
            flatten_toml(k, v, &mut self.strings);
        }
        Ok(())
    }
}

fn flatten_toml(prefix: &str, value: &toml::Value, out: &mut HashMap<String, String>) {
    match value {
        toml::Value::String(s) => {
            out.insert(prefix.to_string(), s.clone());
        }
        toml::Value::Table(tbl) => {
            for (k, v) in tbl {
                let next = format!("{prefix}.{k}");
                flatten_toml(&next, v, out);
            }
        }
        _ => {}
    }
}

struct I18nState {
    configured: String,
    active_code: String,
    raw_locale_tag: String,
    /// `None` when the active locale *is* English: lookups then use `fallback` directly instead
    /// of a second parsed copy of en.toml (~1000 strings) per process.
    active_override: Option<Catalog>,
    fallback: Catalog,
}

impl I18nState {
    fn build(config_locale: Option<&str>) -> Self {
        let fallback = load_catalog("en").unwrap_or_else(|| {
            Catalog::from_toml_str(EMBEDDED_EN).expect("embedded en.toml valid")
        });

        let (configured, raw_tag) = resolve_locale_spec(config_locale);
        let candidates = locale_candidates(&raw_tag);

        let mut active = None;
        let mut active_code = "en".to_string();
        for cand in &candidates {
            if cand == "en" {
                // English is the fallback catalog itself: don't parse/store it twice.
                active_code = fallback.meta.code.clone();
                break;
            }
            if let Some(cat) = load_catalog(cand) {
                active_code = cat.meta.code.clone();
                active = Some(cat);
                break;
            }
        }

        Self {
            configured,
            active_code,
            raw_locale_tag: raw_tag,
            active_override: active,
            fallback,
        }
    }

    fn active(&self) -> &Catalog {
        self.active_override.as_ref().unwrap_or(&self.fallback)
    }

    fn lookup(&self, key: &str) -> Option<&str> {
        self.active_override
            .as_ref()
            .and_then(|a| a.strings.get(key))
            .or_else(|| self.fallback.strings.get(key))
            .map(String::as_str)
    }
}

static STATE: OnceLock<RwLock<I18nState>> = OnceLock::new();

/// Catalogs an application brings along (`code`, TOML), laid over the built-in catalog of the
/// same code in the order they were added. Overrides from locale directories still win.
static APP_CATALOGS: RwLock<Vec<(String, &'static str)>> = RwLock::new(Vec::new());

/// Adds an application's own strings, e.g. `[("en", include_str!("en.toml")), ("de", …)]`.
/// An app outside this repo keeps its texts in its own catalogs this way and still follows the
/// desktop's locale and formats. A code the desktop has no catalog for becomes a locale of its
/// own. Takes effect at once, also when i18n was already initialized.
pub fn add_app_catalogs(catalogs: &[(&str, &'static str)]) {
    if let Ok(mut list) = APP_CATALOGS.write() {
        list.extend(
            catalogs
                .iter()
                .map(|&(code, raw)| (code.to_ascii_lowercase(), raw)),
        );
    }
    let Some(lock) = STATE.get() else {
        return;
    };
    let configured = lock.read().map(|s| s.configured.clone()).ok();
    let new_state = I18nState::build_ignoring_env_override(configured.as_deref());
    if let Ok(mut guard) = lock.write() {
        *guard = new_state;
    }
}

fn state_lock() -> &'static RwLock<I18nState> {
    STATE.get_or_init(|| RwLock::new(I18nState::build(None)))
}

/// Initialize global i18n state using the standard resolution chain:
/// `VEXEL_LOCALE` -> `vexel.kdl` (`locale "..."`) -> `LC_ALL` -> `LC_MESSAGES` -> `LANG` -> `"en"`.
pub fn init() {
    let new_state = I18nState::build(None);
    if let Some(lock) = STATE.get() {
        if let Ok(mut guard) = lock.write() {
            *guard = new_state;
        }
    } else {
        let _ = STATE.set(RwLock::new(new_state));
    }
}

/// Initialize global i18n state using an explicit `locale` value from `VexelConfig`
/// (`None` or `Some("auto")` falls back to environment variables).
pub fn init_with_config(config_locale: Option<&str>) {
    let new_state = I18nState::build(config_locale);
    if let Some(lock) = STATE.get() {
        if let Ok(mut guard) = lock.write() {
            *guard = new_state;
        }
    } else {
        let _ = STATE.set(RwLock::new(new_state));
    }
}

/// Reload locale settings from `vexel.kdl`, environment variables, and external locale directories.
pub fn reload() {
    init();
}

/// Switch active locale at runtime (`"auto"`, `"de"`, `"en"`, `"de_DE.UTF-8"`, etc.).
/// Returns the resolved active locale code.
pub fn set_locale(spec: &str) -> String {
    let trimmed = spec.trim();
    let cfg_opt = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        Some("auto")
    } else {
        Some(trimmed)
    };
    let new_state = I18nState::build_ignoring_env_override(cfg_opt);
    let code = new_state.active_code.clone();
    if let Ok(mut guard) = state_lock().write() {
        *guard = new_state;
    }
    code
}

impl I18nState {
    fn build_ignoring_env_override(spec: Option<&str>) -> Self {
        let fallback = load_catalog("en").unwrap_or_else(|| {
            Catalog::from_toml_str(EMBEDDED_EN).expect("embedded en.toml valid")
        });

        let (configured, raw_tag) = match spec.map(str::trim) {
            Some(s) if !s.is_empty() && !s.eq_ignore_ascii_case("auto") => {
                (s.to_string(), s.to_string())
            }
            _ => (
                "auto".to_string(),
                env_locale_tag().unwrap_or_else(|| "en".to_string()),
            ),
        };

        let candidates = locale_candidates(&raw_tag);
        let mut active = None;
        let mut active_code = "en".to_string();
        for cand in &candidates {
            if cand == "en" {
                active_code = fallback.meta.code.clone();
                break;
            }
            if let Some(cat) = load_catalog(cand) {
                active_code = cat.meta.code.clone();
                active = Some(cat);
                break;
            }
        }
        Self {
            configured,
            active_code,
            raw_locale_tag: raw_tag,
            active_override: active,
            fallback,
        }
    }
}

/// Active resolved locale code (e.g. `"de"` or `"en"`).
pub fn current_locale() -> String {
    state_lock()
        .read()
        .map(|s| s.active_code.clone())
        .unwrap_or_else(|_| "en".to_string())
}

/// Configured locale spec (`"auto"`, `"de"`, `"en"`, ...).
pub fn configured_locale() -> String {
    state_lock()
        .read()
        .map(|s| s.configured.clone())
        .unwrap_or_else(|_| "auto".to_string())
}

/// Active locale metadata snapshot.
pub fn current_meta() -> LocaleMeta {
    state_lock()
        .read()
        .map(|s| s.active().meta.clone())
        .unwrap_or_default()
}

/// Returns a POSIX locale string suitable for `org.freedesktop.PolicyKit1` (e.g. `"de_DE.UTF-8"`).
pub fn polkit_locale() -> String {
    let (active, raw) = state_lock()
        .read()
        .map(|s| (s.active_code.clone(), s.raw_locale_tag.clone()))
        .unwrap_or_else(|_| ("en".to_string(), "en_US.UTF-8".to_string()));

    // If raw tag already has region + encoding and matches active language, preserve it
    let raw_lang = raw
        .split(['.', '@', '_', '-'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if raw_lang == active && raw.contains('_') {
        if raw.contains('.') {
            return raw;
        }
        return format!("{raw}.UTF-8");
    }

    match active.as_str() {
        "de" => "de_DE.UTF-8".to_string(),
        "en" => "en_US.UTF-8".to_string(),
        other => format!("{other}_{}.UTF-8", other.to_ascii_uppercase()),
    }
}

/// Lists all available locales (built-in + discovered from locale directories), sorted by code.
pub fn available_locales() -> Vec<LocaleInfo> {
    let mut map: BTreeMap<String, LocaleInfo> = BTreeMap::new();

    for &(code, raw) in BUILTIN_LOCALES {
        if let Ok(cat) = Catalog::from_toml_str(raw) {
            map.insert(
                code.to_string(),
                LocaleInfo {
                    code: cat.meta.code,
                    name: cat.meta.name,
                    english_name: cat.meta.english_name,
                },
            );
        }
    }

    // Scan external locale directories (lowest priority first so higher priority overrides metadata)
    let mut dirs = locale_search_dirs();
    dirs.reverse();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let code = stem.to_ascii_lowercase();
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            if let Ok(cat) = Catalog::from_toml_str(&raw) {
                let resolved_code = if cat.meta.code.is_empty() {
                    code.clone()
                } else {
                    cat.meta.code.to_ascii_lowercase()
                };
                map.insert(
                    resolved_code.clone(),
                    LocaleInfo {
                        code: resolved_code,
                        name: cat.meta.name,
                        english_name: cat.meta.english_name,
                    },
                );
            }
        }
    }

    map.into_values().collect()
}

/// Look up a translated string by key. Falls back to English, then to the key itself.
pub fn t(key: &str) -> String {
    state_lock()
        .read()
        .ok()
        .and_then(|s| s.lookup(key).map(str::to_string))
        .unwrap_or_else(|| key.to_string())
}

/// Look up the English (fallback) string by key, regardless of the active locale.
/// Useful for bilingual search aliases (e.g. matching "Settings" while UI locale is German).
pub fn t_en(key: &str) -> String {
    state_lock()
        .read()
        .ok()
        .and_then(|s| s.fallback.strings.get(key).cloned())
        .unwrap_or_else(|| key.to_string())
}

/// Look up a translated string and substitute named `{placeholders}`.
pub fn tf(key: &str, args: &[(&str, &str)]) -> String {
    let mut out = t(key);
    for &(name, value) in args {
        let needle = format!("{{{name}}}");
        if out.contains(&needle) {
            out = out.replace(&needle, value);
        }
    }
    out
}

/// Pluralized translation lookup. Looks up `{key}.zero` (when `count == 0`, if present),
/// `{key}.one` (when `count == 1`), or `{key}.other`, substituting `{count}`.
pub fn tn(key: &str, count: usize) -> String {
    tnf(key, count, &[])
}

/// Pluralized translation lookup with additional named `{placeholders}`.
pub fn tnf(key: &str, count: usize, args: &[(&str, &str)]) -> String {
    let template = state_lock()
        .read()
        .ok()
        .and_then(|s| {
            if count == 0 {
                let z = format!("{key}.zero");
                if let Some(v) = s.lookup(&z) {
                    return Some(v.to_string());
                }
            }
            let suffix = if count == 1 { "one" } else { "other" };
            let full = format!("{key}.{suffix}");
            s.lookup(&full)
                .or_else(|| s.lookup(key))
                .map(str::to_string)
        })
        .unwrap_or_else(|| key.to_string());

    let count_str = count.to_string();
    let mut out = template.replace("{count}", &count_str);
    for &(name, value) in args {
        let needle = format!("{{{name}}}");
        if out.contains(&needle) {
            out = out.replace(&needle, value);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Date, time, number & byte formatting (l10n)
// ---------------------------------------------------------------------------

/// Localized full month name (`month` in `1..=12`).
pub fn month_name(month: u32) -> String {
    state_lock()
        .read()
        .ok()
        .and_then(|s| {
            s.active()
                .meta
                .months
                .get(month.saturating_sub(1) as usize)
                .cloned()
        })
        .unwrap_or_else(|| format!("{month:02}"))
}

/// Localized short month name (`month` in `1..=12`).
pub fn month_short(month: u32) -> String {
    state_lock()
        .read()
        .ok()
        .and_then(|s| {
            s.active()
                .meta
                .months_short
                .get(month.saturating_sub(1) as usize)
                .cloned()
        })
        .unwrap_or_else(|| format!("{month:02}"))
}

/// Localized full weekday name (`weekday_mon0`: `0` = Monday .. `6` = Sunday).
pub fn weekday_name(weekday_mon0: u32) -> String {
    state_lock()
        .read()
        .ok()
        .and_then(|s| {
            s.active()
                .meta
                .weekdays
                .get((weekday_mon0 % 7) as usize)
                .cloned()
        })
        .unwrap_or_default()
}

/// Localized short weekday name (`weekday_mon0`: `0` = Monday .. `6` = Sunday).
pub fn weekday_short(weekday_mon0: u32) -> String {
    state_lock()
        .read()
        .ok()
        .and_then(|s| {
            s.active()
                .meta
                .weekdays_short
                .get((weekday_mon0 % 7) as usize)
                .cloned()
        })
        .unwrap_or_default()
}

/// All 7 localized short weekday headers (Monday .. Sunday).
pub fn weekdays_short() -> [String; 7] {
    state_lock()
        .read()
        .map(|s| s.active().meta.weekdays_short.clone())
        .unwrap_or_else(|_| LocaleMeta::default().weekdays_short)
}

/// First day of week (`0` = Monday, `6` = Sunday).
pub fn first_day_of_week() -> u8 {
    state_lock()
        .read()
        .map(|s| s.active().meta.first_day_of_week)
        .unwrap_or(0)
}

/// Formats a numeric date using the active locale's `date_format` (e.g. `12.12.2026` or `2026-12-12`).
pub fn format_date(year: i32, month: u32, day: u32) -> String {
    if let Ok(s) = state_lock().read() {
        let meta = &s.active().meta;
        return apply_date_template(&meta.date_format, meta, year, month, day, None);
    }
    let meta = LocaleMeta::default();
    apply_date_template(&meta.date_format, &meta, year, month, day, None)
}

/// Formats a short date using `short_date_format`.
pub fn format_short_date(year: i32, month: u32, day: u32) -> String {
    if let Ok(s) = state_lock().read() {
        let meta = &s.active().meta;
        return apply_date_template(&meta.short_date_format, meta, year, month, day, None);
    }
    let meta = LocaleMeta::default();
    apply_date_template(&meta.short_date_format, &meta, year, month, day, None)
}

/// Formats a long date including weekday and month name (e.g. `Samstag, 12. Dezember 2026` / `Saturday, December 12, 2026`).
/// `weekday_mon0`: `0` = Monday .. `6` = Sunday.
pub fn format_long_date(year: i32, month: u32, day: u32, weekday_mon0: u32) -> String {
    if let Ok(s) = state_lock().read() {
        let meta = &s.active().meta;
        return apply_date_template(
            &meta.long_date_format,
            meta,
            year,
            month,
            day,
            Some(weekday_mon0),
        );
    }
    let meta = LocaleMeta::default();
    apply_date_template(
        &meta.long_date_format,
        &meta,
        year,
        month,
        day,
        Some(weekday_mon0),
    )
}

fn format_time_with(time_24h: bool, hour: u32, minute: u32) -> String {
    if time_24h {
        format!("{hour:02}:{minute:02}")
    } else {
        let (h12, suffix) = match hour % 24 {
            0 => (12, "AM"),
            1..=11 => (hour % 24, "AM"),
            12 => (12, "PM"),
            h => (h - 12, "PM"),
        };
        format!("{h12}:{minute:02} {suffix}")
    }
}

/// Formats time (`hour`: `0..=23`, `minute`: `0..=59`) respecting `time_24h`.
pub fn format_time(hour: u32, minute: u32) -> String {
    let time_24h = state_lock()
        .read()
        .map(|s| s.active().meta.time_24h)
        .unwrap_or(true);
    format_time_with(time_24h, hour, minute)
}

/// Formats date + time together (e.g. for file modification timestamps).
pub fn format_datetime(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> String {
    if let Ok(s) = state_lock().read() {
        let meta = &s.active().meta;
        let d = apply_date_template(&meta.date_format, meta, year, month, day, None);
        let t = format_time_with(meta.time_24h, hour, minute);
        return format!("{d} {t}");
    }
    format!(
        "{} {}",
        format_date(year, month, day),
        format_time(hour, minute)
    )
}

/// Formats a floating-point number using the active locale's decimal separator.
pub fn format_decimal(value: f64, decimals: usize) -> String {
    let s = format!("{value:.decimals$}");
    if let Ok(guard) = state_lock().read() {
        let sep = guard.active().meta.decimal_sep.as_str();
        if sep == "." {
            return s;
        }
        return s.replace('.', sep);
    }
    s
}

/// Formats a byte size with locale-aware decimal separator.
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MIB {
        format!("{} KiB", format_decimal(b / KIB, 1))
    } else if b < GIB {
        format!("{} MiB", format_decimal(b / MIB, 1))
    } else if b < TIB {
        format!("{} GiB", format_decimal(b / GIB, 2))
    } else {
        format!("{} TiB", format_decimal(b / TIB, 2))
    }
}

/// Names the keys of a shortcut as they are printed on the keyboards of the active locale,
/// e.g. `Ctrl+Shift+Del` -> `Strg+Umschalt+Entf`. For display only.
pub fn key_combo(combo: &str) -> String {
    combo
        .split('+')
        .map(|part| {
            let key = match part.trim() {
                "Ctrl" => "keys.ctrl",
                "Shift" => "keys.shift",
                "Del" | "Delete" => "keys.del",
                "Space" => "keys.space",
                "Insert" => "keys.insert",
                "Home" => "keys.home",
                "End" => "keys.end",
                "PageUp" => "keys.page_up",
                "PageDown" => "keys.page_down",
                _ => return part.to_string(),
            };
            part.replace(part.trim(), &t(key))
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn apply_date_template(
    tpl: &str,
    meta: &LocaleMeta,
    year: i32,
    month: u32,
    day: u32,
    weekday_mon0: Option<u32>,
) -> String {
    let m_idx = month.saturating_sub(1) as usize;
    let m_name = meta.months.get(m_idx).map(String::as_str).unwrap_or("");
    let m_short = meta
        .months_short
        .get(m_idx)
        .map(String::as_str)
        .unwrap_or("");
    let wd_name = weekday_mon0
        .and_then(|w| meta.weekdays.get((w % 7) as usize))
        .map(String::as_str)
        .unwrap_or("");
    let wd_short = weekday_mon0
        .and_then(|w| meta.weekdays_short.get((w % 7) as usize))
        .map(String::as_str)
        .unwrap_or("");

    tpl.replace("{year:04}", &format!("{year:04}"))
        .replace("{year}", &year.to_string())
        .replace("{month:02}", &format!("{month:02}"))
        .replace("{month}", &month.to_string())
        .replace("{day:02}", &format!("{day:02}"))
        .replace("{day}", &day.to_string())
        .replace("{month_name}", m_name)
        .replace("{month_short}", m_short)
        .replace("{weekday}", wd_name)
        .replace("{weekday_short}", wd_short)
}

// ---------------------------------------------------------------------------
// Freedesktop .desktop Entry Localization
// ---------------------------------------------------------------------------

/// Returns ordered locale tags for matching Freedesktop `.desktop` keys like `Name[de_DE]` / `Name[de]`.
pub fn desktop_locale_candidates() -> Vec<String> {
    let (active, raw) = state_lock()
        .read()
        .map(|s| (s.active_code.clone(), s.raw_locale_tag.clone()))
        .unwrap_or_else(|_| ("en".to_string(), "en".to_string()));

    let mut out = Vec::new();
    // Strip encoding (.UTF-8) and modifier (@euro)
    let stripped = raw.split(['.', '@']).next().unwrap_or("").replace('-', "_");
    let raw_lang = stripped
        .split('_')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    if raw_lang == active && stripped.contains('_') {
        out.push(stripped.clone());
    }
    if !active.is_empty() && !out.iter().any(|c| c.eq_ignore_ascii_case(&active)) {
        out.push(active);
    }
    out
}

/// Picks the best localized value from parsed `[Desktop Entry]` `(key, value)` pairs.
/// For example with `base_key = "Name"` and active locale `de_DE`:
/// prefers `Name[de_DE]` > `Name[de]` > `Name`.
pub fn pick_desktop_localized<'a>(
    entries: &'a [(String, String)],
    base_key: &str,
) -> Option<&'a str> {
    let candidates = desktop_locale_candidates();
    for cand in &candidates {
        let localized_key = format!("{base_key}[{cand}]");
        if let Some((_, val)) = entries.iter().find(|(k, _)| k == &localized_key) {
            if !val.is_empty() {
                return Some(val.as_str());
            }
        }
    }
    entries
        .iter()
        .find(|(k, _)| k == base_key)
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
}

// ---------------------------------------------------------------------------
// Resolution & loading internals
// ---------------------------------------------------------------------------

fn resolve_locale_spec(config_locale: Option<&str>) -> (String, String) {
    // 1. Explicit runtime environment override (`VEXEL_LOCALE=en`)
    if let Ok(env_override) = env::var("VEXEL_LOCALE") {
        let trimmed = env_override.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("auto") {
            return (trimmed.to_string(), trimmed.to_string());
        }
    }

    // 2. Explicit config argument OR `locale "..."` in `vexel.kdl`
    let cfg_val = config_locale
        .map(str::to_string)
        .or_else(read_locale_from_vexel_kdl);

    if let Some(val) = cfg_val {
        let trimmed = val.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("auto") {
            return (trimmed.to_string(), trimmed.to_string());
        }
    }

    // 3. POSIX environment chain: LC_ALL -> LC_MESSAGES -> LANG -> fallback "en"
    let raw = env_locale_tag().unwrap_or_else(|| "en".to_string());
    ("auto".to_string(), raw)
}

fn env_locale_tag() -> Option<String> {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Normalizes a POSIX/BCP-47 locale tag (e.g. `"de_DE.UTF-8"`, `"en-GB"`) into ordered catalog lookup codes.
pub fn locale_candidates(tag: &str) -> Vec<String> {
    let cleaned = tag.trim();
    if cleaned.is_empty()
        || cleaned.eq_ignore_ascii_case("c")
        || cleaned.eq_ignore_ascii_case("posix")
        || cleaned.to_ascii_lowercase().starts_with("c.")
        || cleaned.to_ascii_lowercase().starts_with("posix.")
    {
        return vec!["en".to_string()];
    }

    let base = cleaned
        .split(['.', '@'])
        .next()
        .unwrap_or("")
        .replace('-', "_")
        .to_ascii_lowercase();

    let mut out = Vec::new();
    if !base.is_empty() {
        out.push(base.clone());
        if let Some((lang, _region)) = base.split_once('_') {
            if !lang.is_empty() && lang != base {
                out.push(lang.to_string());
            }
        }
    }
    if !out.iter().any(|c| c == "en") {
        out.push("en".to_string());
    }
    out
}

fn locale_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(dir) = env::var("VEXEL_LOCALES_DIR") {
        if !dir.trim().is_empty() {
            dirs.push(PathBuf::from(dir));
        }
    }
    if let Ok(xdg_data) = env::var("XDG_DATA_HOME") {
        if !xdg_data.trim().is_empty() {
            dirs.push(PathBuf::from(xdg_data).join("vexel/locales"));
        }
    } else if let Ok(home) = env::var("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/vexel/locales"));
    }
    dirs.push(PathBuf::from("locales"));
    if let Ok(xdg_dirs) = env::var("XDG_DATA_DIRS") {
        for part in xdg_dirs.split(':').filter(|p| !p.trim().is_empty()) {
            dirs.push(PathBuf::from(part).join("vexel/locales"));
        }
    }
    dirs.push(PathBuf::from("/run/current-system/sw/share/vexel/locales"));
    dirs.push(PathBuf::from("/usr/share/vexel/locales"));
    dirs
}

fn load_catalog(code: &str) -> Option<Catalog> {
    let code_lc = code.to_ascii_lowercase();
    let mut catalog = BUILTIN_LOCALES
        .iter()
        .find(|&&(c, _)| c == code_lc)
        .and_then(|&(_, raw)| Catalog::from_toml_str(raw).ok());

    if let Ok(apps) = APP_CATALOGS.read() {
        for (_, raw) in apps.iter().filter(|(c, _)| *c == code_lc) {
            if let Some(ref mut existing) = catalog {
                let _ = existing.overlay(raw);
            } else if let Ok(parsed) = Catalog::from_toml_str(raw) {
                catalog = Some(parsed);
            }
        }
    }

    // Apply external overrides from lowest priority to highest priority
    let mut dirs = locale_search_dirs();
    dirs.reverse();
    for dir in dirs {
        let path = dir.join(format!("{code_lc}.toml"));
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        if let Some(ref mut existing) = catalog {
            let _ = existing.overlay(&raw);
        } else if let Ok(parsed) = Catalog::from_toml_str(&raw) {
            catalog = Some(parsed);
        }
    }

    catalog
}

fn read_locale_from_vexel_kdl() -> Option<String> {
    let mut paths = Vec::new();
    if let Ok(xdg_cfg) = env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg_cfg.trim();
        if !trimmed.is_empty() {
            paths.push(PathBuf::from(trimmed).join("vexel/vexel.kdl"));
        }
    } else if let Ok(home) = env::var("HOME") {
        paths.push(PathBuf::from(home).join(".config/vexel/vexel.kdl"));
    }
    paths.push(PathBuf::from("config/vexel.kdl"));
    paths.push(PathBuf::from("/etc/vexel/vexel.kdl"));
    if let Ok(themes_dir) = env::var("VEXEL_THEMES_DIR") {
        if let Some(parent) = Path::new(&themes_dir).parent() {
            paths.push(parent.join("vexel.kdl"));
        }
    }
    paths.push(PathBuf::from("/usr/share/vexel/vexel.kdl"));

    for path in paths {
        if let Ok(content) = fs::read_to_string(&path) {
            if let Some(loc) = extract_locale_from_kdl(&content) {
                return Some(loc);
            }
            // Stop at the first existing config file so defaults aren't overridden by fallback files
            return None;
        }
    }
    None
}

fn extract_locale_from_kdl(content: &str) -> Option<String> {
    for raw_line in content.lines() {
        // Strip // comments outside quotes
        let line = strip_kdl_comment(raw_line).trim();
        if let Some(rest) = line.strip_prefix("locale") {
            if rest.starts_with(char::is_whitespace) {
                let rest = rest.trim();
                if let Some(inner) = rest.strip_prefix('"') {
                    if let Some(end) = inner.find('"') {
                        return Some(inner[..end].to_string());
                    }
                }
            }
        }
    }
    None
}

fn strip_kdl_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_quotes = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_quotes = !in_quotes;
        } else if !in_quotes && i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn extract_placeholders(s: &str) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'{' {
                if let Some(rel_end) = s[i + 1..].find('}') {
                    let inner = &s[i + 1..i + 1 + rel_end];
                    if !inner.is_empty() && !inner.contains('{') {
                        set.insert(inner.to_string());
                    }
                    i = i + 1 + rel_end + 1;
                    continue;
                }
            }
            i += 1;
        }
        set
    }

    #[test]
    fn embedded_catalogs_parse_and_have_exact_key_parity() {
        let en = Catalog::from_toml_str(EMBEDDED_EN).expect("en.toml must parse");
        let de = Catalog::from_toml_str(EMBEDDED_DE).expect("de.toml must parse");

        assert_eq!(en.meta.code, "en");
        assert_eq!(de.meta.code, "de");

        let en_keys: BTreeSet<&String> = en.strings.keys().collect();
        let de_keys: BTreeSet<&String> = de.strings.keys().collect();

        let missing_in_de: Vec<&&String> = en_keys.difference(&de_keys).collect();
        let missing_in_en: Vec<&&String> = de_keys.difference(&en_keys).collect();

        assert!(
            missing_in_de.is_empty(),
            "Keys present in en.toml but missing in de.toml: {missing_in_de:?}"
        );
        assert!(
            missing_in_en.is_empty(),
            "Keys present in de.toml but missing in en.toml: {missing_in_en:?}"
        );

        // Verify placeholder parity for every key
        for key in &en_keys {
            let en_ph = extract_placeholders(&en.strings[*key]);
            let de_ph = extract_placeholders(&de.strings[*key]);
            assert_eq!(
                en_ph, de_ph,
                "Placeholder mismatch for key '{key}': en={en_ph:?}, de={de_ph:?}"
            );
        }
    }

    #[test]
    fn locale_candidate_negotiation() {
        assert_eq!(locale_candidates("de_DE.UTF-8"), vec!["de_de", "de", "en"]);
        assert_eq!(locale_candidates("en-GB"), vec!["en_gb", "en"]);
        assert_eq!(locale_candidates("C"), vec!["en"]);
        assert_eq!(locale_candidates("POSIX"), vec!["en"]);
        assert_eq!(locale_candidates("C.UTF-8"), vec!["en"]);
        assert_eq!(locale_candidates("fr_FR@euro"), vec!["fr_fr", "fr", "en"]);
    }

    #[test]
    fn kdl_locale_extraction() {
        let sample = r#"
// locale "fr"
theme "slate-carbon"
locale "de" // inline comment
ui {
    scale 1.25
}
"#;
        assert_eq!(extract_locale_from_kdl(sample), Some("de".to_string()));
        assert_eq!(
            extract_locale_from_kdl("// locale \"de\"\ntheme \"x\""),
            None
        );
    }

    #[test]
    fn formatting_and_desktop_locale_switching() {
        set_locale("de");
        assert_eq!(current_locale(), "de");
        assert_eq!(format_date(2026, 12, 5), "05.12.2026");
        assert_eq!(
            format_long_date(2026, 12, 12, 5),
            "Samstag, 12. Dezember 2026"
        );
        assert_eq!(format_time(9, 5), "09:05");
        assert_eq!(format_decimal(12.5, 1), "12,5");
        assert_eq!(format_bytes(3 << 30), "3,00 GiB");
        assert_eq!(key_combo("Ctrl+Shift+Del"), "Strg+Umschalt+Entf");
        assert_eq!(key_combo("Super + Space"), "Super + Leertaste");
        assert_eq!(key_combo("Ctrl++"), "Strg++");
        assert_eq!(key_combo("F2"), "F2");

        let entries = vec![
            ("Name".to_string(), "Files".to_string()),
            ("Name[de]".to_string(), "Dateien".to_string()),
        ];
        assert_eq!(pick_desktop_localized(&entries, "Name"), Some("Dateien"));

        set_locale("en");
        assert_eq!(current_locale(), "en");
        assert_eq!(format_date(2026, 12, 5), "2026-12-05");
        assert_eq!(
            format_long_date(2026, 12, 12, 5),
            "Saturday, December 12, 2026"
        );
        assert_eq!(format_decimal(12.5, 1), "12.5");
        assert_eq!(key_combo("Ctrl+Shift+Del"), "Ctrl+Shift+Del");
        assert_eq!(pick_desktop_localized(&entries, "Name"), Some("Files"));
    }

    #[test]
    fn app_catalogs_overlay_the_builtin_ones() {
        add_app_catalogs(&[
            (
                "en",
                "[app_test]\ngreeting = \"Hello\"\nonly_en = \"English only\"\n",
            ),
            ("DE", "[app_test]\ngreeting = \"Hallo\"\n"),
            ("xx", "[app_test]\ngreeting = \"Xx\"\n"),
        ]);
        let de = load_catalog("de").expect("de catalog");
        assert_eq!(
            de.meta.code, "de",
            "the app catalog must not replace the meta"
        );
        assert_eq!(
            de.strings.get("app_test.greeting").map(String::as_str),
            Some("Hallo")
        );
        assert!(
            de.strings.contains_key("common.cancel"),
            "built-in strings stay"
        );
        let en = load_catalog("en").expect("en catalog");
        assert_eq!(
            en.strings.get("app_test.only_en").map(String::as_str),
            Some("English only")
        );
        let xx = load_catalog("xx").expect("an app-only locale loads");
        assert_eq!(
            xx.strings.get("app_test.greeting").map(String::as_str),
            Some("Xx")
        );
    }
}
