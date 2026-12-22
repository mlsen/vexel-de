use std::borrow::{Borrow, Cow};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style as FontStyle, SwashCache, Weight,
    Wrap,
};

use crate::canvas::Canvas;
use crate::color::Color;

const MAX_LABEL_CACHE_ENTRIES: usize = 2048;
/// Byte budget for rasterized label masks: at 2x scale a single label mask is ~5-10 KiB, so the
/// entry cap alone allowed 10-20 MiB (e.g. after typing a lot into the launcher).
const MAX_LABEL_CACHE_BYTES: usize = 2 * 1024 * 1024;
const MAX_CACHED_TEXT_BYTES: usize = 180;
const MAX_WRAPPED_CACHE_ENTRIES: usize = 256;
/// Byte budget for cached paragraphs: one description is 50-100 KiB (five times that with
/// colour emoji), so the entry cap alone allowed well over 10 MiB after browsing a few pages.
const MAX_WRAPPED_CACHE_BYTES: usize = 2 * 1024 * 1024;
const MAX_CACHED_WRAPPED_BYTES: usize = 1024;
const SWASH_RESET_INTERVAL: u32 = 16_384;

trait LabelKey {
    fn text(&self) -> &str;
    fn family(&self) -> &str;
    fn monospace(&self) -> bool;
    fn size_tenths(&self) -> u32;
    fn bold(&self) -> bool;
}

impl PartialEq for dyn LabelKey + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.size_tenths() == other.size_tenths()
            && self.bold() == other.bold()
            && self.monospace() == other.monospace()
            && self.text() == other.text()
            && self.family() == other.family()
    }
}

impl Eq for dyn LabelKey + '_ {}

impl Hash for dyn LabelKey + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.text().hash(state);
        self.family().hash(state);
        self.monospace().hash(state);
        self.size_tenths().hash(state);
        self.bold().hash(state);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TextCacheKey {
    text: String,
    family: String,
    monospace: bool,
    size_tenths: u32,
    bold: bool,
}

impl LabelKey for TextCacheKey {
    fn text(&self) -> &str {
        &self.text
    }
    fn family(&self) -> &str {
        &self.family
    }
    fn monospace(&self) -> bool {
        self.monospace
    }
    fn size_tenths(&self) -> u32 {
        self.size_tenths
    }
    fn bold(&self) -> bool {
        self.bold
    }
}

impl Hash for TextCacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.text.as_str().hash(state);
        self.family.as_str().hash(state);
        self.monospace.hash(state);
        self.size_tenths.hash(state);
        self.bold.hash(state);
    }
}

impl<'a> Borrow<dyn LabelKey + 'a> for TextCacheKey {
    fn borrow(&self) -> &(dyn LabelKey + 'a) {
        self
    }
}

struct BorrowedLabelKey<'a> {
    text: &'a str,
    family: &'a str,
    monospace: bool,
    size_tenths: u32,
    bold: bool,
}

impl LabelKey for BorrowedLabelKey<'_> {
    fn text(&self) -> &str {
        self.text
    }
    fn family(&self) -> &str {
        self.family
    }
    fn monospace(&self) -> bool {
        self.monospace
    }
    fn size_tenths(&self) -> u32 {
        self.size_tenths
    }
    fn bold(&self) -> bool {
        self.bold
    }
}

trait EllipsisLookup {
    fn text(&self) -> &str;
    fn family(&self) -> &str;
    fn monospace(&self) -> bool;
    fn size_tenths(&self) -> u32;
    fn bold(&self) -> bool;
    fn budget_px(&self) -> i32;
}

impl PartialEq for dyn EllipsisLookup + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.budget_px() == other.budget_px()
            && self.size_tenths() == other.size_tenths()
            && self.bold() == other.bold()
            && self.monospace() == other.monospace()
            && self.text() == other.text()
            && self.family() == other.family()
    }
}

impl Eq for dyn EllipsisLookup + '_ {}

impl Hash for dyn EllipsisLookup + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.text().hash(state);
        self.family().hash(state);
        self.monospace().hash(state);
        self.size_tenths().hash(state);
        self.bold().hash(state);
        self.budget_px().hash(state);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EllipsisCacheKey {
    label: TextCacheKey,
    budget_px: i32,
}

impl EllipsisLookup for EllipsisCacheKey {
    fn text(&self) -> &str {
        &self.label.text
    }
    fn family(&self) -> &str {
        &self.label.family
    }
    fn monospace(&self) -> bool {
        self.label.monospace
    }
    fn size_tenths(&self) -> u32 {
        self.label.size_tenths
    }
    fn bold(&self) -> bool {
        self.label.bold
    }
    fn budget_px(&self) -> i32 {
        self.budget_px
    }
}

impl Hash for EllipsisCacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.label.text.as_str().hash(state);
        self.label.family.as_str().hash(state);
        self.label.monospace.hash(state);
        self.label.size_tenths.hash(state);
        self.label.bold.hash(state);
        self.budget_px.hash(state);
    }
}

impl<'a> Borrow<dyn EllipsisLookup + 'a> for EllipsisCacheKey {
    fn borrow(&self) -> &(dyn EllipsisLookup + 'a) {
        self
    }
}

struct BorrowedEllipsisKey<'a> {
    text: &'a str,
    family: &'a str,
    monospace: bool,
    size_tenths: u32,
    bold: bool,
    budget_px: i32,
}

impl EllipsisLookup for BorrowedEllipsisKey<'_> {
    fn text(&self) -> &str {
        self.text
    }
    fn family(&self) -> &str {
        self.family
    }
    fn monospace(&self) -> bool {
        self.monospace
    }
    fn size_tenths(&self) -> u32 {
        self.size_tenths
    }
    fn bold(&self) -> bool {
        self.bold
    }
    fn budget_px(&self) -> i32 {
        self.budget_px
    }
}

trait WrappedLookup {
    fn text(&self) -> &str;
    fn family(&self) -> &str;
    fn monospace(&self) -> bool;
    fn size_tenths(&self) -> u32;
    fn bold(&self) -> bool;
    fn max_w(&self) -> i32;
    fn spacing_hundredths(&self) -> u32;
}

impl PartialEq for dyn WrappedLookup + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.max_w() == other.max_w()
            && self.spacing_hundredths() == other.spacing_hundredths()
            && self.size_tenths() == other.size_tenths()
            && self.bold() == other.bold()
            && self.monospace() == other.monospace()
            && self.text() == other.text()
            && self.family() == other.family()
    }
}

impl Eq for dyn WrappedLookup + '_ {}

impl Hash for dyn WrappedLookup + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.text().hash(state);
        self.family().hash(state);
        self.monospace().hash(state);
        self.size_tenths().hash(state);
        self.bold().hash(state);
        self.max_w().hash(state);
        self.spacing_hundredths().hash(state);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WrappedCacheKey {
    label: TextCacheKey,
    max_w: i32,
    spacing_hundredths: u32,
}

impl WrappedLookup for WrappedCacheKey {
    fn text(&self) -> &str {
        &self.label.text
    }
    fn family(&self) -> &str {
        &self.label.family
    }
    fn monospace(&self) -> bool {
        self.label.monospace
    }
    fn size_tenths(&self) -> u32 {
        self.label.size_tenths
    }
    fn bold(&self) -> bool {
        self.label.bold
    }
    fn max_w(&self) -> i32 {
        self.max_w
    }
    fn spacing_hundredths(&self) -> u32 {
        self.spacing_hundredths
    }
}

impl Hash for WrappedCacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.label.text.as_str().hash(state);
        self.label.family.as_str().hash(state);
        self.label.monospace.hash(state);
        self.label.size_tenths.hash(state);
        self.label.bold.hash(state);
        self.max_w.hash(state);
        self.spacing_hundredths.hash(state);
    }
}

impl<'a> Borrow<dyn WrappedLookup + 'a> for WrappedCacheKey {
    fn borrow(&self) -> &(dyn WrappedLookup + 'a) {
        self
    }
}

struct BorrowedWrappedKey<'a> {
    text: &'a str,
    family: &'a str,
    monospace: bool,
    size_tenths: u32,
    bold: bool,
    max_w: i32,
    spacing_hundredths: u32,
}

impl WrappedLookup for BorrowedWrappedKey<'_> {
    fn text(&self) -> &str {
        self.text
    }
    fn family(&self) -> &str {
        self.family
    }
    fn monospace(&self) -> bool {
        self.monospace
    }
    fn size_tenths(&self) -> u32 {
        self.size_tenths
    }
    fn bold(&self) -> bool {
        self.bold
    }
    fn max_w(&self) -> i32 {
        self.max_w
    }
    fn spacing_hundredths(&self) -> u32 {
        self.spacing_hundredths
    }
}

/// Tightly cropped rasterized text: an alpha mask for the tinted glyphs plus, if the text
/// has any, the pixels of colour glyphs (emoji).
#[derive(Debug, Clone, Default)]
struct TextRaster {
    offset_x: i32,
    offset_y: i32,
    width: u32,
    height: u32,
    mask: Vec<u8>,
    /// Straight-alpha RGBA pixels of colour glyphs (emoji), same size as `mask`.
    /// Those pixels are zero in `mask`, so the text keeps its tint elsewhere.
    color: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
struct CachedWrapped {
    total_h: i32,
    raster: TextRaster,
    last_used: u64,
}

#[derive(Debug, Clone)]
struct CachedLabel {
    text_w: f32,
    line_h: f32,
    raster: TextRaster,
    last_used: u64,
}

/// Sentinel base colour for text rasterization: monochrome glyphs come back in
/// exactly this colour, anything else is a colour glyph (e.g. Noto Color Emoji).
const MASK_SENTINEL: Color = Color {
    r: 1,
    g: 2,
    b: 3,
    a: 255,
};

impl TextRaster {
    fn bytes(&self) -> usize {
        self.mask.len() + self.color.as_ref().map_or(0, Vec::len)
    }

    /// Blits with the raster's origin at `(x, y)`, clipped to `(cx0..cx1, cy0..cy1)`.
    #[allow(clippy::too_many_arguments)]
    fn blit(
        &self,
        canvas: &mut Canvas,
        x: i32,
        y: i32,
        cx0: i32,
        cy0: i32,
        cx1: i32,
        cy1: i32,
        tint: Color,
    ) {
        let (x, y) = (x + self.offset_x, y + self.offset_y);
        canvas.blit_alpha_mask_clipped(
            &self.mask,
            self.width,
            self.height,
            x,
            y,
            cx0,
            cy0,
            cx1,
            cy1,
            tint,
        );
        if let Some(rgba) = &self.color {
            canvas.blit_rgba_clipped(
                rgba,
                self.width,
                self.height,
                x,
                y,
                cx0,
                cy0,
                cx1,
                cy1,
                tint.a,
            );
        }
    }
}

/// Single-line labels must stay on one line: cosmic-text starts a new line at every `\n`
/// and `\r`, and the second line would be drawn below the label (window titles, file names
/// and clipboard snippets can contain them). Both become a space, which keeps every byte
/// offset valid for the original text.
fn single_line(text: &str) -> Cow<'_, str> {
    if !text.bytes().any(|b| b == b'\n' || b == b'\r') {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.chars()
            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
            .collect(),
    )
}

/// Pre-rasterized single-cell alpha mask for ultra-fast monospace terminal grid rendering.
#[derive(Debug, Clone)]
pub struct RasterizedGlyph {
    pub width: u32,
    pub height: u32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub mask: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy)]
pub struct TextStyle<'a> {
    pub font_family: Option<&'a str>,
    pub monospace: bool,
    pub size: f32,
    pub bold: bool,
    pub color: Color,
    pub align: TextAlign,
}

impl<'a> Default for TextStyle<'a> {
    fn default() -> Self {
        Self {
            font_family: None,
            monospace: false,
            size: 13.0,
            bold: false,
            color: Color::WHITE,
            align: TextAlign::Left,
        }
    }
}

pub struct TextEngine {
    font_system: FontSystem,
    swash_cache: SwashCache,
    label_cache: HashMap<TextCacheKey, CachedLabel>,
    /// Shaping-only width cache so `measure_width()` never rasterizes bitmaps or poisons `label_cache`.
    width_cache: HashMap<TextCacheKey, f32>,
    /// Cached ellipsis cutoff byte offsets keyed by `(TextCacheKey, budget_px)` so overflowing labels
    /// never re-shape or allocate keys on cache hit in `draw_text_ellipsized`.
    ellipsis_cache: HashMap<EllipsisCacheKey, usize>,
    /// Bounded cache for word-wrapped paragraphs (descriptions, toasts, cards).
    wrapped_cache: HashMap<WrappedCacheKey, CachedWrapped>,
    /// Small cache mapping `(family, desired_weight, italic)` -> resolved `Weight`
    /// so we never linearly scan the entire font database on every uncached label/glyph.
    weight_cache: Vec<(String, u16, bool, Weight)>,
    /// Reusable pixel-sample scratch buffer for glyph/label rasterization.
    samples_scratch: Vec<(i32, i32, u8)>,
    cache_tick: u64,
    eviction_count: u32,
    raster_ops: u32,
    /// Sum of `TextRaster::bytes()` over `label_cache`.
    label_cache_bytes: usize,
    /// Sum of `TextRaster::bytes()` over `wrapped_cache`.
    wrapped_cache_bytes: usize,
}

impl Default for TextEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// Monospace families whose Regular/Bold upright faces stay flagged as monospace (and are
/// therefore pre-loaded by cosmic-text and used as monospace fallbacks).
const PRELOADED_MONO_FAMILIES: &[&str] = &[
    "JetBrainsMono Nerd Font",
    "JetBrainsMono Nerd Font Mono",
    "JetBrains Mono",
    "Fira Mono",
    "DejaVu Sans Mono",
    "Noto Sans Mono",
    "Liberation Mono",
];

/// Same as `FontSystem::new()`, minus its most expensive side effect.
///
/// cosmic-text 0.12 eagerly parses and caches *every* face flagged `monospaced` at start-up.
/// With Nerd Fonts and a few coding fonts installed that is dozens of faces: ~16 MiB of
/// anonymous memory plus ~17 MiB of touched font pages in *every* VEXEL process. Here only
/// the Regular/Bold upright faces of a few common monospace families keep the flag. All
/// faces stay in the database, so any font can still be selected by family name (terminal,
/// editor and settings font pickers are unaffected); only the automatic monospace glyph
/// fallback considers fewer candidates.
fn build_font_system() -> FontSystem {
    use cosmic_text::fontdb;

    let mut db = fontdb::Database::new();
    // Keep cosmic-text's defaults so unnamed `Family::*` lookups resolve exactly as before.
    db.set_monospace_family("Fira Mono");
    db.set_sans_serif_family("Fira Sans");
    db.set_serif_family("DejaVu Serif");
    db.load_system_fonts();

    let keep_mono = |info: &fontdb::FaceInfo| {
        let upright = info.style == fontdb::Style::Normal;
        let regular_or_bold = matches!(info.weight.0, 400 | 700);
        upright
            && regular_or_bold
            && info
                .families
                .iter()
                .any(|(name, _)| PRELOADED_MONO_FAMILIES.iter().any(|f| f == name))
    };
    let demote: Vec<fontdb::FaceInfo> = db
        .faces()
        .filter(|f| f.monospaced && !keep_mono(f))
        .cloned()
        .collect();
    for mut info in demote {
        db.remove_face(info.id);
        info.monospaced = false;
        info.id = fontdb::ID::dummy();
        db.push_face_info(info);
    }

    // cosmic-text pre-loads fonts on rayon's *global* pool, which otherwise spawns one
    // never-exiting worker per CPU core in every VEXEL process (16 idle threads on a 16-core
    // machine). The few faces left to pre-load don't need that; ignore the error if the pool
    // was already initialized.
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .thread_name(|_| "vexel-font-load".into())
        .build_global();

    FontSystem::new_with_locale_and_db(system_locale(), db)
}

/// BCP-47 style locale like cosmic-text's `sys_locale` lookup (`de_DE.UTF-8` -> `de-DE`).
fn system_locale() -> String {
    ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .map(|v| v.trim().to_string())
        .find(|v| !v.is_empty() && v != "C" && v != "POSIX")
        .map(|v| {
            let base = v.split(['.', '@']).next().unwrap_or("en_US");
            base.replace('_', "-")
        })
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "en-US".to_string())
}

impl TextEngine {
    pub fn new() -> Self {
        Self {
            font_system: build_font_system(),
            swash_cache: SwashCache::new(),
            label_cache: HashMap::with_capacity(256),
            width_cache: HashMap::with_capacity(256),
            ellipsis_cache: HashMap::with_capacity(128),
            wrapped_cache: HashMap::with_capacity(64),
            weight_cache: Vec::with_capacity(16),
            samples_scratch: Vec::with_capacity(512),
            cache_tick: 0,
            eviction_count: 0,
            raster_ops: 0,
            label_cache_bytes: 0,
            wrapped_cache_bytes: 0,
        }
    }

    /// Drops all rasterized/shaped text caches (e.g. after a large popup with many labels was
    /// closed). They refill lazily on the next draw.
    pub fn trim(&mut self) {
        self.label_cache = HashMap::new();
        self.label_cache_bytes = 0;
        self.width_cache = HashMap::new();
        self.ellipsis_cache = HashMap::new();
        self.wrapped_cache = HashMap::new();
        self.wrapped_cache_bytes = 0;
        self.swash_cache = SwashCache::new();
    }

    /// Returns `(ui_families, mono_families)` discovered from the system Fontconfig/font DB,
    /// filtered to clean base families with preferred desktop/coding fonts surfaced first.
    pub fn list_installed_fonts(&self) -> (Vec<String>, Vec<String>) {
        let mut ui_set = std::collections::BTreeSet::<String>::new();
        let mut mono_set = std::collections::BTreeSet::<String>::new();

        let is_clutter_family = |name: &str| -> bool {
            if name.is_empty() || name.starts_with('.') {
                return true;
            }
            let low = name.to_ascii_lowercase();
            // Skip emoji/symbol/math/non-Latin regional sub-families
            for bad in [
                "emoji",
                "symbol",
                "dingbat",
                "math",
                "arabic",
                "hebrew",
                "thai",
                "devanagari",
                "chinese",
                "japanese",
                "korean",
                "cjk",
                "cyrillic",
                "braille",
                "coptic",
                "gothic",
                "khmer",
                "lao",
                "myanmar",
                "tibetan",
                "georgian",
                "armenian",
                "ethiopic",
                "cherokee",
                "gujarati",
                "gurmukhi",
                "kannada",
                "malayalam",
                "oriya",
                "sinhala",
                "tamil",
                "telugu",
                "bengali",
            ] {
                if low.contains(bad) {
                    return true;
                }
            }
            // Skip weight/width/Powerline/NF/Variable sub-family duplicates
            for suffix in [
                " extralight",
                " semilight",
                " semibold",
                " light",
                " thin",
                " medium",
                " medm",
                " extlt",
                " smbld",
                " text",
                " black",
                " heavy",
                " hairline",
                " ultralight",
                " condensed",
                " cond",
                " var",
                " variable",
                " nl",
                " narrow",
                " display",
                " caption",
                " subhead",
                " italic",
                " bold",
            ] {
                if low.ends_with(suffix) {
                    return true;
                }
            }
            false
        };

        for face in self.font_system.db().faces() {
            // Use the primary family name of the face (avoids sub-weight aliases in face.families[1..])
            let Some((raw_name, _)) = face.families.first() else {
                continue;
            };
            let name = raw_name.trim();
            if is_clutter_family(name) {
                continue;
            }
            let low = name.to_ascii_lowercase();
            if face.monospaced
                || low.contains("mono")
                || low.contains("code")
                || low == "hack"
                || low == "iosevka"
            {
                mono_set.insert(name.to_string());
            } else {
                ui_set.insert(name.to_string());
            }
        }
        let ui_preferred = [
            "Inter",
            "Roboto",
            "Cantarell",
            "IBM Plex Sans",
            "Liberation Sans",
            "Noto Sans",
            "Ubuntu",
            "DejaVu Sans",
        ];
        let mono_preferred = [
            "JetBrains Mono",
            "Fira Code",
            "Hack",
            "Source Code Pro",
            "Liberation Mono",
            "IBM Plex Mono",
            "Cascadia Code",
            "Cascadia Mono",
            "Iosevka",
            "Ubuntu Mono",
            "DejaVu Sans Mono",
        ];
        let sort_preferred =
            |set: std::collections::BTreeSet<String>, prefs: &[&str]| -> Vec<String> {
                let mut out = Vec::with_capacity(set.len());
                for &p in prefs {
                    if set.contains(p) {
                        out.push(p.to_string());
                    }
                }
                for f in set {
                    if !out.iter().any(|x| x == &f) {
                        out.push(f);
                    }
                }
                out
            };
        (
            sort_preferred(ui_set, &ui_preferred),
            sort_preferred(mono_set, &mono_preferred),
        )
    }

    fn borrowed_key<'a>(
        text: &'a str,
        family: &'a str,
        style: &TextStyle<'_>,
    ) -> BorrowedLabelKey<'a> {
        BorrowedLabelKey {
            text,
            family,
            monospace: style.monospace,
            size_tenths: (style.size.max(8.0) * 10.0).round() as u32,
            bold: style.bold,
        }
    }

    fn cache_key(text: &str, style: &TextStyle<'_>) -> TextCacheKey {
        TextCacheKey {
            text: text.to_string(),
            family: style.font_family.unwrap_or("").to_string(),
            monospace: style.monospace,
            size_tenths: (style.size.max(8.0) * 10.0).round() as u32,
            bold: style.bold,
        }
    }

    /// Evicts the least-recently-used half of `label_cache` instead of dropping all entries at once.
    fn evict_stale_labels(&mut self) {
        if self.label_cache.len() < MAX_LABEL_CACHE_ENTRIES
            && self.label_cache_bytes < MAX_LABEL_CACHE_BYTES
        {
            return;
        }
        let mut ticks: Vec<u64> = self.label_cache.values().map(|v| v.last_used).collect();
        let mid = ticks.len() / 2;
        let (_, median, _) = ticks.select_nth_unstable(mid);
        let cutoff = *median;
        self.label_cache.retain(|_, v| v.last_used > cutoff);
        self.label_cache_bytes = self.label_cache.values().map(|v| v.raster.bytes()).sum();
        self.eviction_count = self.eviction_count.wrapping_add(1);
        // Only reset SwashCache every 8 label evictions to avoid frame hitches while still bounding RAM.
        if self.eviction_count.is_multiple_of(8) {
            self.swash_cache = SwashCache::new();
        }
    }

    fn bump_raster_ops(&mut self) {
        self.raster_ops = self.raster_ops.wrapping_add(1);
        if self.raster_ops.is_multiple_of(SWASH_RESET_INTERVAL) {
            self.swash_cache = SwashCache::new();
        }
    }

    fn evict_stale_wrapped(&mut self) {
        if self.wrapped_cache.len() < MAX_WRAPPED_CACHE_ENTRIES
            && self.wrapped_cache_bytes < MAX_WRAPPED_CACHE_BYTES
        {
            return;
        }
        let mut ticks: Vec<u64> = self.wrapped_cache.values().map(|v| v.last_used).collect();
        if ticks.is_empty() {
            self.wrapped_cache_bytes = 0;
            return;
        }
        let mid = ticks.len() / 2;
        let (_, median, _) = ticks.select_nth_unstable(mid);
        let cutoff = *median;
        self.wrapped_cache.retain(|_, v| v.last_used > cutoff);
        self.wrapped_cache_bytes = self.wrapped_cache.values().map(|v| v.raster.bytes()).sum();
    }

    /// Draws the shaped `buffer` into a tightly cropped [`TextRaster`].
    fn rasterize_buffer(&mut self, buffer: &Buffer) -> TextRaster {
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        let mut samples = std::mem::take(&mut self.samples_scratch);
        samples.clear();
        // Colour glyph pixels (emoji): (x, y, [r, g, b, a]).
        let mut color_samples: Vec<(i32, i32, [u8; 4])> = Vec::new();

        buffer.draw(
            &mut self.font_system,
            &mut self.swash_cache,
            MASK_SENTINEL.to_cosmic(),
            |gx, gy, w, h, color| {
                let a = color.a();
                if a == 0 {
                    return;
                }
                let is_color = (color.r(), color.g(), color.b())
                    != (MASK_SENTINEL.r, MASK_SENTINEL.g, MASK_SENTINEL.b);
                for dy in 0..h as i32 {
                    let py = gy + dy;
                    for dx in 0..w as i32 {
                        let px = gx + dx;
                        min_x = min_x.min(px);
                        min_y = min_y.min(py);
                        max_x = max_x.max(px);
                        max_y = max_y.max(py);
                        if is_color {
                            color_samples.push((px, py, [color.r(), color.g(), color.b(), a]));
                        } else {
                            samples.push((px, py, a));
                        }
                    }
                }
            },
        );

        if samples.is_empty() && color_samples.is_empty() {
            self.samples_scratch = samples;
            return TextRaster::default();
        }

        let width = (max_x - min_x + 1) as u32;
        let height = (max_y - min_y + 1) as u32;
        let mut mask = vec![0u8; (width * height) as usize];
        for &(px, py, a) in &samples {
            let idx = ((py - min_y) as u32 * width + (px - min_x) as u32) as usize;
            if a > mask[idx] {
                mask[idx] = a;
            }
        }
        let color = if color_samples.is_empty() {
            None
        } else {
            let mut rgba = vec![0u8; (width * height) as usize * 4];
            for &(px, py, c) in &color_samples {
                let idx = ((py - min_y) as u32 * width + (px - min_x) as u32) as usize;
                mask[idx] = 0;
                if c[3] >= rgba[idx * 4 + 3] {
                    rgba[idx * 4..idx * 4 + 4].copy_from_slice(&c);
                }
            }
            Some(rgba)
        };
        if samples.capacity() > 65_536 {
            samples = Vec::with_capacity(512);
        }
        self.samples_scratch = samples;

        TextRaster {
            offset_x: min_x,
            offset_y: min_y,
            width,
            height,
            mask,
            color,
        }
    }

    fn rasterize_label(&mut self, text: &str, style: &TextStyle<'_>) -> CachedLabel {
        self.bump_raster_ops();
        let size = style.size.max(8.0);
        let line_h = (size * 1.32).ceil();
        let attrs = self.build_attrs(style);
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        buffer.set_size(&mut self.font_system, Some(4096.0), Some(line_h * 2.0));
        buffer.set_text(
            &mut self.font_system,
            &single_line(text),
            attrs,
            Shaping::Advanced,
        );
        buffer.shape_until_scroll(&mut self.font_system, false);

        let text_w = buffer.layout_runs().next().map(|r| r.line_w).unwrap_or(0.0);
        let raster = self.rasterize_buffer(&buffer);
        self.cache_tick = self.cache_tick.wrapping_add(1);
        CachedLabel {
            text_w,
            line_h,
            raster,
            last_used: self.cache_tick,
        }
    }

    /// Resolves the closest available weight in `font_system` for an explicit family name
    /// so variable fonts whose default static weight is e.g. 300 (like `FiraCode-VF.ttf`)
    /// match cleanly instead of silently falling back to the generic monospace/sans font.
    /// Results are cached per `(family, desired_weight, italic)` for O(1) lookup.
    fn resolve_weight_for_family(
        &mut self,
        family: Option<&str>,
        desired: Weight,
        italic: bool,
    ) -> Weight {
        let Some(name) = family.filter(|s| !s.is_empty()) else {
            return desired;
        };
        if let Some(&(_, _, _, w)) = self
            .weight_cache
            .iter()
            .find(|(f, d, it, _)| *d == desired.0 && *it == italic && f.eq_ignore_ascii_case(name))
        {
            return w;
        }
        let want_style = if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        };
        let mut best: Option<(u16, Weight)> = None;
        for face in self.font_system.db().faces() {
            if !face
                .families
                .iter()
                .any(|(f, _)| f.eq_ignore_ascii_case(name))
            {
                continue;
            }
            let style_pen: u16 = if face.style == want_style { 0 } else { 500 };
            let diff = face.weight.0.abs_diff(desired.0).saturating_add(style_pen);
            if diff == 0 {
                best = Some((0, desired));
                break;
            }
            if best.map(|(bd, _)| diff < bd).unwrap_or(true) {
                best = Some((diff, face.weight));
            }
        }
        let resolved = best.map(|(_, w)| w).unwrap_or(desired);
        if self.weight_cache.len() >= 64 {
            self.weight_cache.clear();
        }
        self.weight_cache
            .push((name.to_string(), desired.0, italic, resolved));
        resolved
    }

    fn build_attrs<'a>(&mut self, style: &TextStyle<'a>) -> Attrs<'a> {
        let family = match style.font_family {
            Some(name) if !name.is_empty() => Family::Name(name),
            _ if style.monospace => Family::Monospace,
            _ => Family::SansSerif,
        };
        let desired_weight = if style.bold {
            Weight::SEMIBOLD
        } else {
            Weight::NORMAL
        };
        let weight = self.resolve_weight_for_family(style.font_family, desired_weight, false);
        Attrs::new().family(family).weight(weight)
    }

    pub fn measure_width(&mut self, text: &str, style: TextStyle<'_>) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        if text.len() <= MAX_CACHED_TEXT_BYTES {
            let borrowed = Self::borrowed_key(text, style.font_family.unwrap_or(""), &style);
            if let Some(cached) = self.label_cache.get_mut(&borrowed as &dyn LabelKey) {
                self.cache_tick = self.cache_tick.wrapping_add(1);
                cached.last_used = self.cache_tick;
                return cached.text_w;
            }
            if let Some(&w) = self.width_cache.get(&borrowed as &dyn LabelKey) {
                return w;
            }
        }
        let size = style.size.max(8.0);
        let line_h = (size * 1.32).ceil();
        let attrs = self.build_attrs(&style);
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        buffer.set_size(&mut self.font_system, Some(4096.0), Some(line_h * 2.0));
        buffer.set_text(
            &mut self.font_system,
            &single_line(text),
            attrs,
            Shaping::Advanced,
        );
        buffer.shape_until_scroll(&mut self.font_system, false);

        let w = buffer
            .layout_runs()
            .map(|run| run.line_w)
            .fold(0.0_f32, f32::max);
        if text.len() <= MAX_CACHED_TEXT_BYTES {
            if self.width_cache.len() >= 4096 {
                self.width_cache.clear();
            }
            self.width_cache.insert(Self::cache_key(text, &style), w);
        }
        w
    }

    /// Finds the largest UTF-8 byte boundary in `text` whose shaped advance fits within `max_x`
    /// in a single shaping pass (zero bitmap rasterization, zero `label_cache` pollution).
    pub fn byte_offset_for_x(&mut self, text: &str, max_x: f32, style: TextStyle<'_>) -> usize {
        if text.is_empty() || max_x <= 0.0 {
            return 0;
        }
        let size = style.size.max(8.0);
        let line_h = (size * 1.32).ceil();
        let attrs = self.build_attrs(&style);
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        buffer.set_size(&mut self.font_system, Some(8192.0), Some(line_h * 2.0));
        buffer.set_text(
            &mut self.font_system,
            &single_line(text),
            attrs,
            Shaping::Advanced,
        );
        buffer.shape_until_scroll(&mut self.font_system, false);

        let mut best_end = 0usize;
        if let Some(run) = buffer.layout_runs().next() {
            if run.line_w <= max_x {
                return text.len();
            }
            for glyph in run.glyphs {
                if glyph.x + glyph.w <= max_x {
                    best_end = best_end.max(glyph.end.min(text.len()));
                } else {
                    break;
                }
            }
        }
        while best_end > 0 && !text.is_char_boundary(best_end) {
            best_end -= 1;
        }
        best_end
    }

    /// Draws single-line text vertically centered inside `(x, y, max_w, max_h)`, clipped cleanly.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        x: i32,
        y: i32,
        max_w: i32,
        max_h: i32,
        style: TextStyle<'_>,
    ) {
        self.draw_text_clipped(canvas, text, x, y, max_w, max_h, x, x + max_w, style);
    }

    /// Like [`Self::draw_text`], but clipped horizontally to `clip_x0..clip_x1` instead of to
    /// the layout box: text that starts left of a scrolled view keeps its exact position and
    /// only the part inside the view is drawn.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_clipped(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        x: i32,
        y: i32,
        max_w: i32,
        max_h: i32,
        clip_x0: i32,
        clip_x1: i32,
        style: TextStyle<'_>,
    ) {
        if text.is_empty() || max_w <= 2 || max_h <= 2 || clip_x1 <= clip_x0 || style.color.a == 0 {
            return;
        }
        let clip_y0 = y;
        let clip_y1 = y + max_h;
        let aligned_x = |text_w: f32| match style.align {
            TextAlign::Left => x,
            TextAlign::Center => x + ((max_w as f32 - text_w) * 0.5).round() as i32,
            TextAlign::Right => x + (max_w as f32 - text_w).round() as i32,
        };

        if text.len() <= MAX_CACHED_TEXT_BYTES {
            let borrowed = Self::borrowed_key(text, style.font_family.unwrap_or(""), &style);
            if let Some(cached) = self.label_cache.get_mut(&borrowed as &dyn LabelKey) {
                self.cache_tick = self.cache_tick.wrapping_add(1);
                cached.last_used = self.cache_tick;
                let offset_y = y + ((max_h as f32 - cached.line_h) * 0.5).round() as i32;
                cached.raster.blit(
                    canvas,
                    aligned_x(cached.text_w),
                    offset_y,
                    clip_x0,
                    clip_y0,
                    clip_x1,
                    clip_y1,
                    style.color,
                );
                return;
            }
            self.evict_stale_labels();
            let cached = self.rasterize_label(text, &style);
            let offset_y = y + ((max_h as f32 - cached.line_h) * 0.5).round() as i32;
            cached.raster.blit(
                canvas,
                aligned_x(cached.text_w),
                offset_y,
                clip_x0,
                clip_y0,
                clip_x1,
                clip_y1,
                style.color,
            );
            self.label_cache_bytes += cached.raster.bytes();
            if let Some(old) = self
                .label_cache
                .insert(Self::cache_key(text, &style), cached)
            {
                self.label_cache_bytes = self.label_cache_bytes.saturating_sub(old.raster.bytes());
            }
            return;
        }

        let size = style.size.max(8.0);
        let line_h = (size * 1.32).ceil();
        let attrs = self.build_attrs(&style);
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        // One line only: a second one (there is none, see `single_line`) would not be shown.
        buffer.set_size(
            &mut self.font_system,
            Some(max_w as f32 + 64.0),
            Some(line_h * 2.0),
        );
        buffer.set_text(
            &mut self.font_system,
            &single_line(text),
            attrs,
            Shaping::Advanced,
        );
        buffer.shape_until_scroll(&mut self.font_system, false);

        let text_w = buffer.layout_runs().next().map(|r| r.line_w).unwrap_or(0.0);
        let offset_x = aligned_x(text_w);
        let offset_y = y + ((max_h as f32 - line_h) * 0.5).round() as i32;

        buffer.draw(
            &mut self.font_system,
            &mut self.swash_cache,
            style.color.to_cosmic(),
            |gx, gy, w, h, color| {
                let a = color.a();
                if a == 0 {
                    return;
                }
                let px_color = Color::rgba(color.r(), color.g(), color.b(), a);
                for dy in 0..h as i32 {
                    let py = offset_y + gy + dy;
                    if py < clip_y0 || py >= clip_y1 {
                        continue;
                    }
                    for dx in 0..w as i32 {
                        let px = offset_x + gx + dx;
                        if px < clip_x0 || px >= clip_x1 {
                            continue;
                        }
                        canvas.blend_pixel(px, py, px_color);
                    }
                }
            },
        );
    }

    /// Draws single-line text vertically centered inside `(x, y, max_w, max_h)`, truncating
    /// cleanly with an ellipsis (`…`) if the measured text width exceeds `max_w`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_ellipsized(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        x: i32,
        y: i32,
        max_w: i32,
        max_h: i32,
        style: TextStyle<'_>,
    ) {
        if text.is_empty() || max_w <= 2 || max_h <= 2 || style.color.a == 0 {
            return;
        }
        let full_w = self.measure_width(text, style);
        if full_w <= max_w as f32 {
            self.draw_text(canvas, text, x, y, max_w, max_h, style);
            return;
        }
        let ellipsis = "…";
        let ell_w = self.measure_width(ellipsis, style);
        let budget = (max_w as f32 - ell_w).max(0.0);
        if budget <= 1.0 {
            self.draw_text(canvas, ellipsis, x, y, max_w, max_h, style);
            return;
        }
        // Cached single-pass glyph-advance cutoff (zero allocations on cache hit!)
        let budget_i = budget.round() as i32;
        let byte_end = if text.len() <= MAX_CACHED_TEXT_BYTES {
            let borrowed = BorrowedEllipsisKey {
                text,
                family: style.font_family.unwrap_or(""),
                monospace: style.monospace,
                size_tenths: (style.size.max(8.0) * 10.0).round() as u32,
                bold: style.bold,
                budget_px: budget_i,
            };
            if let Some(&cached_end) = self.ellipsis_cache.get(&borrowed as &dyn EllipsisLookup) {
                cached_end.min(text.len())
            } else {
                let end = self.byte_offset_for_x(text, budget, style);
                if self.ellipsis_cache.len() >= 1024 {
                    self.ellipsis_cache.clear();
                }
                self.ellipsis_cache.insert(
                    EllipsisCacheKey {
                        label: Self::cache_key(text, &style),
                        budget_px: budget_i,
                    },
                    end,
                );
                end
            }
        } else {
            self.byte_offset_for_x(text, budget, style)
        };
        let mut out = String::with_capacity(byte_end + ellipsis.len());
        out.push_str(text[..byte_end].trim_end());
        out.push_str(ellipsis);
        self.draw_text(canvas, &out, x, y, max_w, max_h, style);
    }

    fn rasterize_wrapped(
        &mut self,
        text: &str,
        max_w: i32,
        line_spacing: f32,
        style: &TextStyle<'_>,
    ) -> CachedWrapped {
        self.bump_raster_ops();
        let size = style.size.max(8.0);
        let line_h = (size * line_spacing.max(1.1)).ceil();
        let attrs = self.build_attrs(style);
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.font_system, Wrap::WordOrGlyph);
        buffer.set_size(&mut self.font_system, Some(max_w as f32), None);
        buffer.set_text(&mut self.font_system, text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(&mut self.font_system, false);

        let lines = buffer.layout_runs().count().max(1);
        let total_h = (lines as f32 * line_h).ceil() as i32;
        let raster = self.rasterize_buffer(&buffer);
        self.cache_tick = self.cache_tick.wrapping_add(1);
        CachedWrapped {
            total_h,
            raster,
            last_used: self.cache_tick,
        }
    }

    /// Measures the pixel height of word-wrapped text constrained to `max_w`.
    pub fn measure_wrapped_height(
        &mut self,
        text: &str,
        max_w: i32,
        line_spacing: f32,
        style: TextStyle<'_>,
    ) -> i32 {
        if text.is_empty() || max_w <= 4 {
            return 0;
        }
        let spacing_hundredths = (line_spacing.max(1.1) * 100.0).round() as u32;
        if text.len() <= MAX_CACHED_WRAPPED_BYTES {
            let borrowed = BorrowedWrappedKey {
                text,
                family: style.font_family.unwrap_or(""),
                monospace: style.monospace,
                size_tenths: (style.size.max(8.0) * 10.0).round() as u32,
                bold: style.bold,
                max_w,
                spacing_hundredths,
            };
            if let Some(cached) = self.wrapped_cache.get_mut(&borrowed as &dyn WrappedLookup) {
                self.cache_tick = self.cache_tick.wrapping_add(1);
                cached.last_used = self.cache_tick;
                return cached.total_h;
            }
        }
        let size = style.size.max(8.0);
        let line_h = (size * line_spacing.max(1.1)).ceil();
        let attrs = self.build_attrs(&style);
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.font_system, Wrap::WordOrGlyph);
        buffer.set_size(&mut self.font_system, Some(max_w as f32), None);
        buffer.set_text(&mut self.font_system, text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(&mut self.font_system, false);
        let lines = buffer.layout_runs().count().max(1);
        (lines as f32 * line_h).ceil() as i32
    }

    /// Draws word-wrapped multi-line text top-aligned inside `(x, y, max_w, max_h)`, returning
    /// the rendered height in pixels (clamped to `max_h`).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_wrapped(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        x: i32,
        y: i32,
        max_w: i32,
        max_h: i32,
        line_spacing: f32,
        style: TextStyle<'_>,
    ) -> i32 {
        if text.is_empty() || max_w <= 4 || max_h <= 4 || style.color.a == 0 {
            return 0;
        }
        let spacing_hundredths = (line_spacing.max(1.1) * 100.0).round() as u32;
        if text.len() <= MAX_CACHED_WRAPPED_BYTES {
            let borrowed = BorrowedWrappedKey {
                text,
                family: style.font_family.unwrap_or(""),
                monospace: style.monospace,
                size_tenths: (style.size.max(8.0) * 10.0).round() as u32,
                bold: style.bold,
                max_w,
                spacing_hundredths,
            };
            if let Some(cached) = self.wrapped_cache.get_mut(&borrowed as &dyn WrappedLookup) {
                self.cache_tick = self.cache_tick.wrapping_add(1);
                cached.last_used = self.cache_tick;
                cached
                    .raster
                    .blit(canvas, x, y, x, y, x + max_w, y + max_h, style.color);
                return cached.total_h.min(max_h);
            }
            self.evict_stale_wrapped();
            let cached = self.rasterize_wrapped(text, max_w, line_spacing, &style);
            let total_h = cached.total_h.min(max_h);
            cached
                .raster
                .blit(canvas, x, y, x, y, x + max_w, y + max_h, style.color);
            self.wrapped_cache_bytes += cached.raster.bytes();
            if let Some(old) = self.wrapped_cache.insert(
                WrappedCacheKey {
                    label: Self::cache_key(text, &style),
                    max_w,
                    spacing_hundredths,
                },
                cached,
            ) {
                self.wrapped_cache_bytes =
                    self.wrapped_cache_bytes.saturating_sub(old.raster.bytes());
            }
            return total_h;
        }

        self.bump_raster_ops();
        let size = style.size.max(8.0);
        let line_h = (size * line_spacing.max(1.1)).ceil();
        let attrs = self.build_attrs(&style);
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.font_system, Wrap::WordOrGlyph);
        buffer.set_size(
            &mut self.font_system,
            Some(max_w as f32),
            Some(max_h as f32),
        );
        buffer.set_text(&mut self.font_system, text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(&mut self.font_system, false);

        let lines = buffer.layout_runs().count();
        let total_h = ((lines as f32 * line_h).ceil() as i32).min(max_h);

        let clip_x0 = x;
        let clip_y0 = y;
        let clip_x1 = x + max_w;
        let clip_y1 = y + max_h;

        buffer.draw(
            &mut self.font_system,
            &mut self.swash_cache,
            style.color.to_cosmic(),
            |gx, gy, w, h, color| {
                let a = color.a();
                if a == 0 {
                    return;
                }
                let px_color = Color::rgba(color.r(), color.g(), color.b(), a);
                for dy in 0..h as i32 {
                    let py = y + gy + dy;
                    if py < clip_y0 || py >= clip_y1 {
                        continue;
                    }
                    for dx in 0..w as i32 {
                        let px = x + gx + dx;
                        if px < clip_x0 || px >= clip_x1 {
                            continue;
                        }
                        canvas.blend_pixel(px, py, px_color);
                    }
                }
            },
        );
        total_h
    }

    /// Computes exact integer cell `(width, height)` for a monospace font at `size_px`.
    pub fn measure_mono_cell(&mut self, font_family: Option<&str>, size_px: f32) -> (i32, i32) {
        let size = size_px.max(8.0);
        let line_h = (size * 1.28).ceil();
        let w = self.measure_width(
            "M",
            TextStyle {
                font_family,
                monospace: true,
                size,
                bold: false,
                color: Color::WHITE,
                align: TextAlign::Left,
            },
        );
        ((w.ceil() as i32).max(6), (line_h as i32).max(10))
    }

    /// Rasterizes a single monospace glyph into a tight alpha mask for caching in `vexel-term`.
    pub fn rasterize_mono_glyph(
        &mut self,
        ch: char,
        font_family: Option<&str>,
        size_px: f32,
        bold: bool,
        italic: bool,
    ) -> RasterizedGlyph {
        self.bump_raster_ops();
        let size = size_px.max(8.0);
        let line_h = (size * 1.28).ceil();
        let mut s = [0u8; 4];
        let text = ch.encode_utf8(&mut s);

        let family = match font_family {
            Some(name) if !name.is_empty() => Family::Name(name),
            _ => Family::Monospace,
        };
        let desired_weight = if bold { Weight::BOLD } else { Weight::NORMAL };
        let weight = self.resolve_weight_for_family(font_family, desired_weight, italic);
        let attrs = Attrs::new().family(family).weight(weight).style(if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        });

        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        buffer.set_size(&mut self.font_system, Some(size * 3.0), Some(line_h * 2.0));
        buffer.set_text(&mut self.font_system, text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(&mut self.font_system, false);

        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        let mut samples: Vec<(i32, i32, u8)> = Vec::with_capacity(128);

        buffer.draw(
            &mut self.font_system,
            &mut self.swash_cache,
            Color::WHITE.to_cosmic(),
            |gx, gy, w, h, color| {
                let a = color.a();
                if a == 0 {
                    return;
                }
                for dy in 0..h as i32 {
                    for dx in 0..w as i32 {
                        let px = gx + dx;
                        let py = gy + dy;
                        min_x = min_x.min(px);
                        min_y = min_y.min(py);
                        max_x = max_x.max(px);
                        max_y = max_y.max(py);
                        samples.push((px, py, a));
                    }
                }
            },
        );

        if samples.is_empty() {
            return RasterizedGlyph {
                width: 0,
                height: 0,
                offset_x: 0,
                offset_y: 0,
                mask: Vec::new(),
            };
        }

        let width = (max_x - min_x + 1) as u32;
        let height = (max_y - min_y + 1) as u32;
        let mut mask = vec![0u8; (width * height) as usize];
        for (px, py, a) in samples {
            let idx = ((py - min_y) as u32 * width + (px - min_x) as u32) as usize;
            if a > mask[idx] {
                mask[idx] = a;
            }
        }

        RasterizedGlyph {
            width,
            height,
            offset_x: min_x,
            offset_y: min_y,
            mask,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_rounded_rect_and_text() {
        let mut canvas = Canvas::new(240, 36).unwrap();
        canvas.clear(Color::from_hex("#181b24").unwrap());
        canvas.fill_rounded_rect(
            4.0,
            4.0,
            232.0,
            28.0,
            5.0,
            Color::from_hex("#1a1e28").unwrap(),
        );

        let mut text = TextEngine::new();
        let w = text.measure_width("VEXEL DE — Terminal", TextStyle::default());
        assert!(w > 20.0);
        text.draw_text(
            &mut canvas,
            "VEXEL DE — Terminal",
            10,
            0,
            220,
            36,
            TextStyle::default(),
        );

        let mut shm = vec![0u8; canvas.as_rgba_bytes().len()];
        canvas.write_wl_shm_argb8888(&mut shm);
        assert!(shm.iter().any(|&b| b != 0));

        // Non-ASCII hex strings must never panic on UTF-8 char boundaries
        assert_eq!(Color::from_hex("#ééé"), None);
        assert_eq!(Color::from_hex("#ü1234"), None);

        // Wrapped text cache renders cleanly and matches measured height
        let mut wrap_canvas = Canvas::new(160, 120).unwrap();
        let h_meas = text.measure_wrapped_height(
            "VEXEL DE wrapped text cache verification across multiple words",
            140,
            1.35,
            TextStyle::default(),
        );
        let h_draw1 = text.draw_text_wrapped(
            &mut wrap_canvas,
            "VEXEL DE wrapped text cache verification across multiple words",
            8,
            8,
            140,
            100,
            1.35,
            TextStyle::default(),
        );
        let h_draw2 = text.draw_text_wrapped(
            &mut wrap_canvas,
            "VEXEL DE wrapped text cache verification across multiple words",
            8,
            8,
            140,
            100,
            1.35,
            TextStyle::default(),
        );
        assert!(h_meas > 0 && h_draw1 == h_draw2 && h_draw1 == h_meas.min(100));
    }

    #[test]
    fn single_line_text_treats_line_breaks_as_spaces() {
        let mut text = TextEngine::new();
        let style = TextStyle {
            size: 14.0,
            ..TextStyle::default()
        };
        let broken = "Erste Zeile\nZweite\r\nDritte";
        let flat = "Erste Zeile Zweite  Dritte";
        assert_eq!(broken.len(), flat.len());

        let mut a = Canvas::new(360, 80).unwrap();
        let mut b = Canvas::new(360, 80).unwrap();
        text.draw_text(&mut a, broken, 4, 0, 352, 80, style);
        text.draw_text(&mut b, flat, 4, 0, 352, 80, style);
        assert!(b.as_rgba_bytes().iter().any(|&v| v != 0));
        assert!(
            a.as_rgba_bytes() == b.as_rgba_bytes(),
            "a second line must not be drawn below the label"
        );
        assert_eq!(
            text.measure_width(broken, style),
            text.measure_width(flat, style)
        );

        // The cut-off must look at the whole text, not only at its first line.
        let budget = text.measure_width("Erste Zeile Zwe", style) + 1.0;
        assert_eq!(
            text.byte_offset_for_x(broken, budget, style),
            text.byte_offset_for_x(flat, budget, style)
        );
        assert!(text.byte_offset_for_x(broken, budget, style) < broken.len());

        let mut c = Canvas::new(120, 80).unwrap();
        let mut d = Canvas::new(120, 80).unwrap();
        text.draw_text_ellipsized(&mut c, broken, 4, 0, 112, 80, style);
        text.draw_text_ellipsized(&mut d, flat, 4, 0, 112, 80, style);
        assert!(c.as_rgba_bytes() == d.as_rgba_bytes());

        // Longer than the label cache limit: the uncached path behaves the same.
        let long_broken = format!("{}\nunten", "x".repeat(MAX_CACHED_TEXT_BYTES));
        let long_flat = long_broken.replace('\n', " ");
        let mut e = Canvas::new(200, 80).unwrap();
        let mut f = Canvas::new(200, 80).unwrap();
        text.draw_text(&mut e, &long_broken, 0, 0, 200, 80, style);
        text.draw_text(&mut f, &long_flat, 0, 0, 200, 80, style);
        assert!(e.as_rgba_bytes() == f.as_rgba_bytes());
    }

    /// Pixels that are clearly neither the tint nor transparent, i.e. from a colour glyph.
    fn colour_pixels(canvas: &Canvas) -> usize {
        canvas
            .as_rgba_bytes()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 200 && px[1].abs_diff(px[0]) > 60)
            .count()
    }

    #[test]
    fn wrapped_text_keeps_colour_glyphs() {
        let mut text = TextEngine::new();
        // Grey tint: every monochrome glyph pixel has r == g == b.
        let style = TextStyle {
            size: 28.0,
            color: Color::rgba(128, 128, 128, 255),
            ..TextStyle::default()
        };
        let sample = "Gut \u{1F600} \u{1F44D}";
        let mut label = Canvas::new(240, 60).unwrap();
        text.draw_text(&mut label, sample, 0, 0, 240, 60, style);
        if colour_pixels(&label) == 0 {
            // No colour emoji font installed (e.g. a minimal build sandbox).
            return;
        }
        // Drawn twice: the first call rasterizes, the second one blits from the cache.
        for _ in 0..2 {
            let mut wrapped = Canvas::new(240, 120).unwrap();
            text.draw_text_wrapped(&mut wrapped, sample, 0, 0, 240, 120, 1.3, style);
            assert!(
                colour_pixels(&wrapped) > 0,
                "emoji in wrapped text must keep their colours"
            );
        }
    }

    #[test]
    fn installed_mono_fonts_are_clean_and_render_distinct_glyphs() {
        let mut text = TextEngine::new();
        let (ui_fonts, mono_fonts) = text.list_installed_fonts();
        assert!(!ui_fonts.is_empty());
        assert!(!mono_fonts.is_empty());
        assert!(
            !mono_fonts
                .iter()
                .any(|f| f.ends_with(" Light") || f.ends_with(" NF")),
            "mono font list should exclude weight/NF sub-variants: {mono_fonts:?}"
        );
        if mono_fonts.len() >= 2 {
            let g0 = text.rasterize_mono_glyph('g', Some(&mono_fonts[0]), 28.0, false, false);
            let g1 = text.rasterize_mono_glyph('g', Some(&mono_fonts[1]), 28.0, false, false);
            assert!(g0.width > 0 && g1.width > 0);
            assert!(
                g0.mask != g1.mask || g0.width != g1.width || g0.height != g1.height,
                "different mono fonts ({}, {}) should render distinct glyphs",
                mono_fonts[0],
                mono_fonts[1]
            );
        }
    }
}
