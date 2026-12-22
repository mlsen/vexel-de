use std::collections::VecDeque;

use vte::{Params, Perform};

const MAX_SCROLLBACK: usize = 5000;
/// Longest window/tab title taken from OSC 0/2.
const MAX_TITLE_CHARS: usize = 256;
/// Longest OSC string the parser keeps, in bytes; whatever follows is dropped up to the
/// terminator. Without a limit an OSC that never ends (a binary file sent to the terminal,
/// a hostile one) grows the buffer with every byte a program prints.
///
/// Window titles are the only OSC this terminal acts on, and they are cut to
/// [`MAX_TITLE_CHARS`] (at most 1 KiB of UTF-8), so 4 KiB is generous. A command with a
/// real payload (OSC 52 clipboard: about 1 MiB of base64) would need its own, larger
/// buffer: this one sits inline in every pane's parser.
pub const MAX_OSC_BYTES: usize = 4096;

/// The escape sequence parser of one pane.
///
/// `vte` only buffers OSC strings, in an inline array of [`MAX_OSC_BYTES`] (it is built
/// without `std` and cannot allocate). DCS strings are handed over byte by byte and the
/// grid drops them, SOS/PM/APC strings are skipped inside the parser: none of them can
/// make it grow.
pub type TermParser = vte::Parser<MAX_OSC_BYTES>;

pub fn new_parser() -> TermParser {
    vte::Parser::new_with_size()
}

/// What a recognised OSC string does once its terminator has arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OscEffect {
    Title(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TermColor {
    DefaultFg,
    DefaultBg,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct CellFlags {
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub strikethrough: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Cell {
    pub ch: char,
    pub fg: TermColor,
    pub bg: TermColor,
    pub flags: CellFlags,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: TermColor::DefaultFg,
            bg: TermColor::DefaultBg,
            flags: CellFlags::default(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct SavedCursor {
    row: usize,
    col: usize,
    fg: TermColor,
    bg: TermColor,
    flags: CellFlags,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    /// Absolute line index across `scrollback` (0..scrollback.len()) + `cells` (scrollback.len()..)
    pub abs_line: usize,
    pub col_start: usize,
    pub col_end: usize, // exclusive
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GridPos {
    pub row: usize,
    pub col: usize,
}

pub struct TerminalGrid {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<Vec<Cell>>,
    pub scrollback: VecDeque<Vec<Cell>>,
    pub max_scrollback: usize,
    pub scroll_offset: usize,

    pub cursor_row: usize,
    pub cursor_col: usize,
    pub cursor_visible: bool,
    wrap_pending: bool,

    pub fg: TermColor,
    pub bg: TermColor,
    pub flags: CellFlags,

    scroll_top: usize,
    scroll_bottom: usize,

    saved_cursor: Option<SavedCursor>,
    alt_cells: Option<Vec<Vec<Cell>>>,
    alt_saved_cursor: Option<SavedCursor>,

    pub title: String,
    pub app_cursor_keys: bool,
    pub bracketed_paste: bool,
    pub auto_wrap: bool,
    /// Active terminal mouse reporting mode (0=off, 1000=normal, 1002=drag, 1003=any-motion)
    pub mouse_mode: u16,
    /// SGR extended mouse coordinates (`?1006h`)
    pub mouse_sgr: bool,
    /// Translate mouse wheel to Up/Down arrows on alternate screen (`?1007h`, default on)
    pub alt_scroll: bool,
    /// Synchronized Output (`?2026h`/`?2026l`)
    pub synchronized_output: bool,
    /// When DEC mode 2026 (synchronized output) was last enabled.
    pub synchronized_since: Option<std::time::Instant>,
    /// Focus in/out reporting (`?1004h`)
    pub focus_reporting: bool,
    /// Optional DECSCUSR cursor style override (`CSI Ps SP q`: 1/2=Block, 3/4=Underline, 5/6=Beam)
    pub cursor_shape_override: Option<u8>,
    pub bell_count: u64,
    pub outgoing_responses: Vec<Vec<u8>>,
    /// An OSC string that ended in ESC: it only counts if `\` follows (ST = `ESC \`).
    /// Any other byte aborts it and starts a new escape sequence.
    pending_osc: Option<OscEffect>,

    /// Selection anchor and moving end. Their `row` is an absolute line (see
    /// [`TerminalGrid::abs_line_for_visible_row`]), not a screen row: the selection stays on
    /// its text while output scrolls it up or the user scrolls the view.
    pub selection: Option<(GridPos, GridPos)>,
}

/// Upper bound for holding back frames during a synchronized update, so a TUI that crashes
/// mid-update can't freeze the display.
pub const SYNC_OUTPUT_MAX_HOLD: std::time::Duration = std::time::Duration::from_millis(150);

impl TerminalGrid {
    /// `true` while an application is inside a synchronized update (DEC mode 2026) that has not
    /// exceeded [`SYNC_OUTPUT_MAX_HOLD`]: drawing now would show a half-updated screen.
    pub fn sync_update_pending(&self) -> bool {
        self.synchronized_output
            && self
                .synchronized_since
                .is_some_and(|t| t.elapsed() < SYNC_OUTPUT_MAX_HOLD)
    }

    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(10);
        let rows = rows.max(2);
        Self {
            cols,
            rows,
            cells: vec![vec![Cell::default(); cols]; rows],
            scrollback: VecDeque::with_capacity(256),
            max_scrollback: MAX_SCROLLBACK,
            scroll_offset: 0,
            cursor_row: 0,
            cursor_col: 0,
            cursor_visible: true,
            wrap_pending: false,
            fg: TermColor::DefaultFg,
            bg: TermColor::DefaultBg,
            flags: CellFlags::default(),
            scroll_top: 0,
            scroll_bottom: rows - 1,
            saved_cursor: None,
            alt_cells: None,
            alt_saved_cursor: None,
            title: "vexel-term".to_string(),
            app_cursor_keys: false,
            bracketed_paste: false,
            auto_wrap: true,
            mouse_mode: 0,
            mouse_sgr: false,
            alt_scroll: true,
            synchronized_output: false,
            synchronized_since: None,
            focus_reporting: false,
            cursor_shape_override: None,
            bell_count: 0,
            outgoing_responses: Vec::new(),
            pending_osc: None,
            selection: None,
        }
    }

    pub fn is_alt_screen(&self) -> bool {
        self.alt_cells.is_some()
    }

    fn apply_osc(&mut self, effect: OscEffect) {
        match effect {
            OscEffect::Title(title) => self.title = title,
        }
    }

    pub fn resize(&mut self, new_cols: usize, new_rows: usize) {
        let new_cols = new_cols.max(10);
        let new_rows = new_rows.max(2);
        if new_cols == self.cols && new_rows == self.rows {
            return;
        }

        for row in &mut self.cells {
            row.resize(new_cols, Cell::default());
        }
        if new_rows > self.rows {
            for _ in self.rows..new_rows {
                self.cells.push(vec![Cell::default(); new_cols]);
            }
        } else if new_rows < self.rows {
            // Preserve scrolled-off top lines into scrollback on primary screen
            let drop_count = self.rows - new_rows;
            let excess_above_cursor = self.cursor_row.saturating_sub(new_rows - 1);
            let push_top = excess_above_cursor.min(drop_count);
            for _ in 0..push_top {
                if !self.cells.is_empty() {
                    let top = self.cells.remove(0);
                    if !self.is_alt_screen() {
                        self.push_scrollback(top);
                    }
                }
            }
            self.cells.truncate(new_rows);
            self.cursor_row = self.cursor_row.saturating_sub(push_top).min(new_rows - 1);
        }

        if let Some(ref mut alt) = self.alt_cells {
            for row in alt.iter_mut() {
                row.resize(new_cols, Cell::default());
            }
            alt.resize(new_rows, vec![Cell::default(); new_cols]);
        }

        self.cols = new_cols;
        self.rows = new_rows;
        self.cursor_col = self.cursor_col.min(new_cols - 1);
        self.cursor_row = self.cursor_row.min(new_rows - 1);
        self.scroll_top = 0;
        self.scroll_bottom = new_rows - 1;
        self.wrap_pending = false;
        self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
        self.selection = None;
    }

    fn blank_cell(&self) -> Cell {
        Cell {
            ch: ' ',
            fg: self.fg,
            bg: self.bg,
            flags: CellFlags::default(),
        }
    }

    pub fn set_max_scrollback(&mut self, limit: usize) {
        self.max_scrollback = limit.clamp(500, 50_000);
        while self.scrollback.len() > self.max_scrollback {
            self.scrollback.pop_front();
            self.selection_lines_dropped(1);
        }
        self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
    }

    /// The oldest `n` scrollback lines are gone: every absolute line index moved down by
    /// `n`. Keeps the selection on its text and cuts off what was dropped.
    fn selection_lines_dropped(&mut self, n: usize) {
        let Some((a, b)) = self.selection else {
            return;
        };
        if a.row < n && b.row < n {
            self.selection = None;
            return;
        }
        let shift = |p: GridPos| {
            if p.row < n {
                GridPos { row: 0, col: 0 }
            } else {
                GridPos {
                    row: p.row - n,
                    col: p.col,
                }
            }
        };
        self.selection = Some((shift(a), shift(b)));
    }

    fn push_scrollback(&mut self, line: Vec<Cell>) {
        while self.scrollback.len() >= self.max_scrollback {
            self.scrollback.pop_front();
            self.selection_lines_dropped(1);
        }
        self.scrollback.push_back(line);
        if self.scroll_offset > 0 {
            self.scroll_offset = (self.scroll_offset + 1).min(self.scrollback.len());
        }
    }

    pub fn scroll_view(&mut self, delta_lines: isize) {
        if self.is_alt_screen() {
            self.scroll_offset = 0;
            return;
        }
        let max_off = self.scrollback.len() as isize;
        let next = (self.scroll_offset as isize + delta_lines).clamp(0, max_off);
        self.scroll_offset = next as usize;
    }

    pub fn visible_row(&self, vis_row: usize) -> Option<&[Cell]> {
        if self.scroll_offset == 0 || self.is_alt_screen() {
            return self.cells.get(vis_row).map(|r| r.as_slice());
        }
        let sb_len = self.scrollback.len();
        let start = sb_len.saturating_sub(self.scroll_offset);
        let idx = start + vis_row;
        if idx < sb_len {
            self.scrollback.get(idx).map(|r| r.as_slice())
        } else {
            self.cells.get(idx - sb_len).map(|r| r.as_slice())
        }
    }

    pub fn normalized_selection(&self) -> Option<(GridPos, GridPos)> {
        let (a, b) = self.selection?;
        if a <= b {
            Some((a, b))
        } else {
            Some((b, a))
        }
    }

    /// Is the cell at screen row `vis_row` (of the current view) selected?
    pub fn is_selected(&self, vis_row: usize, col: usize) -> bool {
        let Some((start, end)) = self.normalized_selection() else {
            return false;
        };
        let pos = self.abs_pos(GridPos { row: vis_row, col });
        pos >= start && pos <= end
    }

    /// Converts a position in the current view into a selection position.
    pub fn abs_pos(&self, vis: GridPos) -> GridPos {
        GridPos {
            row: self.abs_line_for_visible_row(vis.row),
            col: vis.col,
        }
    }

    /// The line with absolute index `abs_line`, in the scrollback or on the screen.
    fn line_at_abs(&self, abs_line: usize) -> Option<&[Cell]> {
        if self.is_alt_screen() {
            return self.cells.get(abs_line).map(|r| r.as_slice());
        }
        let sb_len = self.scrollback.len();
        if abs_line < sb_len {
            self.scrollback.get(abs_line).map(|r| r.as_slice())
        } else {
            self.cells.get(abs_line - sb_len).map(|r| r.as_slice())
        }
    }

    fn total_lines(&self) -> usize {
        if self.is_alt_screen() {
            self.rows
        } else {
            self.scrollback.len() + self.rows
        }
    }

    pub fn extract_selected_text(&self) -> Option<String> {
        let (start, end) = self.normalized_selection()?;
        let mut out = String::new();
        for r in start.row..=end.row.min(self.total_lines().saturating_sub(1)) {
            let Some(line) = self.line_at_abs(r) else {
                continue;
            };
            let c0 = if r == start.row { start.col } else { 0 };
            let c1 = if r == end.row {
                end.col.min(line.len().saturating_sub(1))
            } else {
                line.len().saturating_sub(1)
            };
            if c0 <= c1 && c0 < line.len() {
                let raw: String = line[c0..=c1]
                    .iter()
                    .map(|c| c.ch)
                    .filter(|&ch| ch != WIDE_SPACER)
                    .collect();
                out.push_str(raw.trim_end_matches(' '));
            }
            if r < end.row {
                out.push('\n');
            }
        }
        if out.is_empty() {
            None
        } else {
            Some(out)
        }
    }

    pub fn abs_line_for_visible_row(&self, vis_row: usize) -> usize {
        if self.is_alt_screen() {
            return vis_row;
        }
        let sb_len = self.scrollback.len();
        let start = sb_len.saturating_sub(self.scroll_offset);
        start + vis_row
    }

    /// Searches scrollback + active screen case-insensitively and returns all matches.
    pub fn search(&self, query: &str) -> Vec<SearchMatch> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let q_chars: Vec<char> = q.to_ascii_lowercase().chars().collect();
        let q_len = q_chars.len();
        let mut results = Vec::new();

        let search_line = |abs_line: usize, row: &[Cell], out: &mut Vec<SearchMatch>| {
            if row.len() < q_len {
                return;
            }
            let lower: Vec<char> = row.iter().map(|c| c.ch.to_ascii_lowercase()).collect();
            let mut col = 0;
            while col + q_len <= lower.len() {
                if lower[col..col + q_len] == q_chars[..] {
                    out.push(SearchMatch {
                        abs_line,
                        col_start: col,
                        col_end: col + q_len,
                    });
                    col += q_len;
                } else {
                    col += 1;
                }
            }
        };

        if self.is_alt_screen() {
            for (r, row) in self.cells.iter().enumerate() {
                search_line(r, row, &mut results);
            }
        } else {
            let sb_len = self.scrollback.len();
            for (r, row) in self.scrollback.iter().enumerate() {
                search_line(r, row, &mut results);
            }
            for (r, row) in self.cells.iter().enumerate() {
                search_line(sb_len + r, row, &mut results);
            }
        }
        results
    }

    /// Scrolls the viewport so `abs_line` is comfortably visible (centered when possible).
    pub fn scroll_to_abs_line(&mut self, abs_line: usize) {
        if self.is_alt_screen() {
            self.scroll_offset = 0;
            return;
        }
        let sb_len = self.scrollback.len();
        let desired_top = abs_line.saturating_sub(self.rows / 2);
        let offset = sb_len.saturating_sub(desired_top);
        self.scroll_offset = offset.min(sb_len);
    }

    /// Extracts an `http://`, `https://`, or `file://` URL under `(vis_row, col)`, if any.
    pub fn extract_url_at(&self, vis_row: usize, col: usize) -> Option<String> {
        let line = self.visible_row(vis_row)?;
        if col >= line.len() {
            return None;
        }
        let text: String = line.iter().map(|c| c.ch).collect();
        let chars: Vec<char> = text.chars().collect();
        if chars.get(col).map(|c| c.is_whitespace()).unwrap_or(true) {
            return None;
        }
        let mut start = col;
        while start > 0
            && !chars[start - 1].is_whitespace()
            && !matches!(chars[start - 1], '<' | '"' | '\'' | '(' | '[')
        {
            start -= 1;
        }
        let mut end = col + 1;
        while end < chars.len()
            && !chars[end].is_whitespace()
            && !matches!(chars[end], '>' | '"' | '\'' | ')')
        {
            end += 1;
        }
        let token: String = chars[start..end].iter().collect();
        let trimmed = token.trim_end_matches(['.', ',', ';', ':', '!', '?', ']', '}']);
        if (trimmed.starts_with("https://")
            || trimmed.starts_with("http://")
            || trimmed.starts_with("file://"))
            && trimmed.len() > 8
        {
            return Some(trimmed.to_string());
        }
        None
    }

    /// Encodes a mouse press/release/wheel/motion event for apps requesting DECSET ?1000/?1002/?1003/?1006.
    pub fn encode_mouse_event(
        &self,
        button_code: u8,
        col: usize,
        row: usize,
        press: bool,
        mods_bits: u8,
    ) -> Option<Vec<u8>> {
        if self.mouse_mode == 0 {
            return None;
        }
        let cb = button_code | mods_bits;
        let x = col + 1;
        let y = row + 1;
        if self.mouse_sgr {
            let suffix = if press { 'M' } else { 'm' };
            Some(format!("\x1b[<{cb};{x};{y}{suffix}").into_bytes())
        } else {
            let b = if press { cb } else { 3 | mods_bits };
            let cx = (x.min(223) as u8) + 32;
            let cy = (y.min(223) as u8) + 32;
            Some(vec![0x1b, b'[', b'M', b + 32, cx, cy])
        }
    }

    fn scroll_up_region(&mut self, top: usize, bottom: usize, count: usize) {
        if top > bottom || bottom >= self.rows {
            return;
        }
        let n = count.min(bottom - top + 1);
        let blank = self.blank_cell();
        let save_sb = top == 0 && bottom == self.rows - 1 && !self.is_alt_screen();
        if save_sb {
            for _ in 0..n {
                let mut recycled = if self.scrollback.len() >= self.max_scrollback {
                    self.selection_lines_dropped(1);
                    self.scrollback.pop_front()
                } else {
                    None
                };
                self.cells[top..=bottom].rotate_left(1);
                let new_row = if let Some(mut r) = recycled.take() {
                    r.clear();
                    r.resize(self.cols, blank);
                    r
                } else {
                    vec![blank; self.cols]
                };
                let evicted = std::mem::replace(&mut self.cells[bottom], new_row);
                self.push_scrollback(evicted);
            }
        } else {
            self.cells[top..=bottom].rotate_left(n);
            for row in &mut self.cells[(bottom + 1 - n)..=bottom] {
                row.fill(blank);
            }
        }
    }

    fn scroll_down_region(&mut self, top: usize, bottom: usize, count: usize) {
        if top > bottom || bottom >= self.rows {
            return;
        }
        let n = count.min(bottom - top + 1);
        let blank = self.blank_cell();
        self.cells[top..=bottom].rotate_right(n);
        for row in &mut self.cells[top..(top + n)] {
            row.fill(blank);
        }
    }

    fn linefeed(&mut self) {
        self.wrap_pending = false;
        if self.cursor_row == self.scroll_bottom {
            self.scroll_up_region(self.scroll_top, self.scroll_bottom, 1);
        } else if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        }
    }

    fn reverse_index(&mut self) {
        self.wrap_pending = false;
        if self.cursor_row == self.scroll_top {
            self.scroll_down_region(self.scroll_top, self.scroll_bottom, 1);
        } else if self.cursor_row > 0 {
            self.cursor_row -= 1;
        }
    }

    fn enter_alt_screen(&mut self, save_cursor: bool) {
        if self.alt_cells.is_some() {
            return;
        }
        if save_cursor {
            self.alt_saved_cursor = Some(SavedCursor {
                row: self.cursor_row,
                col: self.cursor_col,
                fg: self.fg,
                bg: self.bg,
                flags: self.flags,
            });
        }
        let prev = std::mem::replace(
            &mut self.cells,
            vec![vec![Cell::default(); self.cols]; self.rows],
        );
        self.alt_cells = Some(prev);
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.scroll_offset = 0;
        self.wrap_pending = false;
        self.selection = None;
    }

    fn leave_alt_screen(&mut self, restore_cursor: bool) {
        if let Some(primary) = self.alt_cells.take() {
            self.cells = primary;
            self.scroll_top = 0;
            self.scroll_bottom = self.rows - 1;
            self.wrap_pending = false;
            self.selection = None;
            if restore_cursor {
                if let Some(sc) = self.alt_saved_cursor.take() {
                    self.cursor_row = sc.row.min(self.rows - 1);
                    self.cursor_col = sc.col.min(self.cols - 1);
                    self.fg = sc.fg;
                    self.bg = sc.bg;
                    self.flags = sc.flags;
                }
            }
        }
    }

    fn apply_sgr(&mut self, params: &Params) {
        let mut iter = params.iter();
        let mut any = false;
        while let Some(sub) = iter.next() {
            any = true;
            let code = sub.first().copied().unwrap_or(0);
            match code {
                0 => {
                    self.fg = TermColor::DefaultFg;
                    self.bg = TermColor::DefaultBg;
                    self.flags = CellFlags::default();
                }
                1 => self.flags.bold = true,
                2 => self.flags.dim = true,
                3 => self.flags.italic = true,
                // `4:0` switches underlining off; `4:1`..`4:5` are underline styles.
                4 => self.flags.underline = sub.get(1) != Some(&0),
                21 => self.flags.underline = true,
                7 => self.flags.inverse = true,
                9 => self.flags.strikethrough = true,
                22 => {
                    self.flags.bold = false;
                    self.flags.dim = false;
                }
                23 => self.flags.italic = false,
                24 => self.flags.underline = false,
                27 => self.flags.inverse = false,
                29 => self.flags.strikethrough = false,
                30..=37 => self.fg = TermColor::Indexed((code - 30) as u8),
                38 => {
                    if let Some(c) = parse_extended_color(sub, &mut iter) {
                        self.fg = c;
                    }
                }
                39 => self.fg = TermColor::DefaultFg,
                40..=47 => self.bg = TermColor::Indexed((code - 40) as u8),
                48 => {
                    if let Some(c) = parse_extended_color(sub, &mut iter) {
                        self.bg = c;
                    }
                }
                49 => self.bg = TermColor::DefaultBg,
                58 => {
                    // Underline colour (not drawn): consume its parameters, or
                    // `58;2;r;g;b` would be read as dim plus three more SGR codes.
                    let _ = parse_extended_color(sub, &mut iter);
                }
                90..=97 => self.fg = TermColor::Indexed((code - 90 + 8) as u8),
                100..=107 => self.bg = TermColor::Indexed((code - 100 + 8) as u8),
                _ => {}
            }
        }
        if !any {
            self.fg = TermColor::DefaultFg;
            self.bg = TermColor::DefaultBg;
            self.flags = CellFlags::default();
        }
    }
}

fn parse_extended_color<'a>(
    sub: &[u16],
    iter: &mut impl Iterator<Item = &'a [u16]>,
) -> Option<TermColor> {
    // Support both colon-separated (38:2:r:g:b / 38:5:n) and semicolon-separated (38;2;r;g;b / 38;5;n)
    if sub.len() >= 3 {
        if sub[1] == 5 {
            return Some(TermColor::Indexed(sub[2].min(255) as u8));
        }
        if sub[1] == 2 && sub.len() >= 5 {
            let off = if sub.len() >= 6 { 3 } else { 2 };
            return Some(TermColor::Rgb(
                sub[off].min(255) as u8,
                sub[off + 1].min(255) as u8,
                sub[off + 2].min(255) as u8,
            ));
        }
    }
    let mode = iter.next()?.first().copied().unwrap_or(0);
    match mode {
        5 => {
            let idx = iter.next()?.first().copied().unwrap_or(0);
            Some(TermColor::Indexed(idx.min(255) as u8))
        }
        2 => {
            let r = iter.next()?.first().copied().unwrap_or(0).min(255) as u8;
            let g = iter.next()?.first().copied().unwrap_or(0).min(255) as u8;
            let b = iter.next()?.first().copied().unwrap_or(0).min(255) as u8;
            Some(TermColor::Rgb(r, g, b))
        }
        _ => None,
    }
}

/// Reads an OSC string as the parser hands it over (split at `;`).
fn parse_osc(params: &[&[u8]]) -> Option<OscEffect> {
    let (cmd, payload) = params.split_first()?;
    if payload.is_empty() {
        return None;
    }
    // The parser stopped storing at `MAX_OSC_BYTES` and skipped the rest.
    let truncated = params.iter().map(|p| p.len()).sum::<usize>() >= MAX_OSC_BYTES;
    match *cmd {
        // A cut-off title is still a title, it is shortened anyway. A command whose payload
        // only works complete (clipboard data, a hyperlink) must be dropped when `truncated`.
        b"0" | b"2" => {
            // The title may contain `;` itself.
            let raw = payload.join(&b';');
            let title = match std::str::from_utf8(&raw) {
                Ok(title) => title,
                // Cut in the middle of a character: keep what is whole.
                Err(e) if truncated => std::str::from_utf8(&raw[..e.valid_up_to()]).ok()?,
                Err(_) => return None,
            };
            let title = title.trim();
            // The title ends up in `xdg_toplevel.set_title`; a Wayland message can't carry
            // more than 4 KiB, so an oversized title from the program's output would cost
            // the connection.
            (!title.is_empty())
                .then(|| OscEffect::Title(title.chars().take(MAX_TITLE_CHARS).collect()))
        }
        _ => None,
    }
}

fn param_or(params: &Params, idx: usize, default: usize) -> usize {
    params
        .iter()
        .nth(idx)
        .and_then(|s| s.first().copied())
        .map(|v| if v == 0 { default } else { v as usize })
        .unwrap_or(default)
}

fn param_raw(params: &Params, idx: usize, default: usize) -> usize {
    params
        .iter()
        .nth(idx)
        .and_then(|s| s.first().copied())
        .map(|v| v as usize)
        .unwrap_or(default)
}

/// Marks the right half of a double-width character (CJK, emoji): the glyph of
/// the cell to its left covers it, and it holds no text of its own.
pub const WIDE_SPACER: char = '\0';

impl TerminalGrid {
    /// Overwriting one half of a double-width character orphans the other half:
    /// blank it so neither a stray glyph nor a stray spacer is left behind.
    fn break_wide_pair_at(&mut self, row: usize, col: usize) {
        let line = &mut self.cells[row];
        if line[col].ch == WIDE_SPACER && col > 0 {
            line[col - 1].ch = ' ';
        }
        if col + 1 < line.len() && line[col + 1].ch == WIDE_SPACER {
            line[col + 1].ch = ' ';
        }
    }
}

impl Perform for TerminalGrid {
    fn print(&mut self, c: char) {
        if self.pending_osc.is_some() {
            self.pending_osc = None;
        }
        // Same widths as the shell and TUIs use (wcwidth): combining marks take
        // no cell, CJK and emoji take two.
        let mut width = unicode_width::UnicodeWidthChar::width(c).unwrap_or(1);
        if width == 0 {
            return;
        }
        if width == 2 && self.cols < 2 {
            width = 1;
        }
        if self.wrap_pending {
            self.wrap_pending = false;
            if self.auto_wrap {
                self.cursor_col = 0;
                self.linefeed();
            }
        }
        // A wide character that does not fit in the last column wraps whole.
        if width == 2 && self.cursor_col + 1 >= self.cols {
            if self.auto_wrap {
                if self.cursor_row < self.rows && self.cursor_col < self.cols {
                    self.break_wide_pair_at(self.cursor_row, self.cursor_col);
                    self.cells[self.cursor_row][self.cursor_col].ch = ' ';
                }
                self.cursor_col = 0;
                self.linefeed();
            } else {
                self.cursor_col = self.cols - 2;
            }
        }
        if self.cursor_row < self.rows && self.cursor_col < self.cols {
            let cell = Cell {
                ch: c,
                fg: self.fg,
                bg: self.bg,
                flags: self.flags,
            };
            self.break_wide_pair_at(self.cursor_row, self.cursor_col);
            self.cells[self.cursor_row][self.cursor_col] = cell;
            if width == 2 {
                self.break_wide_pair_at(self.cursor_row, self.cursor_col + 1);
                self.cells[self.cursor_row][self.cursor_col + 1] = Cell {
                    ch: WIDE_SPACER,
                    ..cell
                };
            }
        }
        if self.cursor_col + width >= self.cols {
            self.cursor_col = self.cols - 1;
            self.wrap_pending = true;
        } else {
            self.cursor_col += width;
        }
    }

    fn execute(&mut self, byte: u8) {
        self.pending_osc = None;
        match byte {
            0x07 => self.bell_count = self.bell_count.wrapping_add(1),
            0x08 => {
                self.wrap_pending = false;
                self.cursor_col = self.cursor_col.saturating_sub(1);
            }
            0x09 => {
                self.wrap_pending = false;
                let next_tab = ((self.cursor_col / 8) + 1) * 8;
                self.cursor_col = next_tab.min(self.cols - 1);
            }
            0x0a..=0x0c => self.linefeed(),
            0x0d => {
                self.wrap_pending = false;
                self.cursor_col = 0;
            }
            _ => {}
        }
    }

    // DCS strings (sixel, DECRQSS, tmux passthrough, …) are not interpreted and nothing of
    // them is kept: `put` gets every byte and drops it.
    fn hook(&mut self, _params: &Params, _intermediates: &[u8], _ignore: bool, _action: char) {
        self.pending_osc = None;
    }
    fn put(&mut self, _byte: u8) {}
    fn unhook(&mut self) {}

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        // The parser reports an OSC string on every byte that ends it: BEL, ESC, CAN and
        // SUB. Only BEL and ST (`ESC \`) terminate it; CAN and SUB cancel it (`execute`
        // follows), and so does ESC followed by anything but `\`.
        self.pending_osc = None;
        let Some(effect) = parse_osc(params) else {
            return;
        };
        if bell_terminated {
            self.apply_osc(effect);
        } else {
            self.pending_osc = Some(effect);
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        self.pending_osc = None;
        let is_private = intermediates.contains(&b'?');

        if is_private {
            let enable = action == 'h';
            if action == 'h' || action == 'l' {
                for sub in params.iter() {
                    match sub.first().copied().unwrap_or(0) {
                        1 => self.app_cursor_keys = enable,
                        7 => self.auto_wrap = enable,
                        25 => self.cursor_visible = enable,
                        47 | 1047 => {
                            if enable {
                                self.enter_alt_screen(false);
                            } else {
                                self.leave_alt_screen(false);
                            }
                        }
                        1000 | 1002 | 1003 => {
                            let mode = sub.first().copied().unwrap_or(0);
                            if enable {
                                self.mouse_mode = mode;
                            } else if self.mouse_mode == mode {
                                self.mouse_mode = 0;
                            }
                        }
                        1004 => self.focus_reporting = enable,
                        1006 => self.mouse_sgr = enable,
                        1007 => self.alt_scroll = enable,
                        1049 => {
                            if enable {
                                self.enter_alt_screen(true);
                            } else {
                                self.leave_alt_screen(true);
                            }
                        }
                        2004 => self.bracketed_paste = enable,
                        2026 => {
                            self.synchronized_output = enable;
                            self.synchronized_since = enable.then(std::time::Instant::now);
                        }
                        _ => {}
                    }
                }
            }
            return;
        }

        // Any other intermediate makes it a different command: fish sends `CSI > 4;1 m`
        // (modifyOtherKeys) before every prompt, kitty-keyboard apps `CSI > 1 u` / `CSI < u`.
        // Read as plain SGR / restore-cursor they underline the prompt or jump the cursor.
        if !intermediates.is_empty() && !(action == 'q' && intermediates == b" ") {
            return;
        }

        match action {
            'A' => {
                self.wrap_pending = false;
                let n = param_or(params, 0, 1);
                let top_bound = if self.cursor_row >= self.scroll_top {
                    self.scroll_top
                } else {
                    0
                };
                self.cursor_row = self.cursor_row.saturating_sub(n).max(top_bound);
            }
            'B' | 'e' => {
                self.wrap_pending = false;
                let n = param_or(params, 0, 1);
                let bot_bound = if self.cursor_row <= self.scroll_bottom {
                    self.scroll_bottom
                } else {
                    self.rows.saturating_sub(1)
                };
                self.cursor_row = (self.cursor_row + n).min(bot_bound);
            }
            'C' | 'a' => {
                self.wrap_pending = false;
                let n = param_or(params, 0, 1);
                self.cursor_col = (self.cursor_col + n).min(self.cols - 1);
            }
            'D' => {
                self.wrap_pending = false;
                let n = param_or(params, 0, 1);
                self.cursor_col = self.cursor_col.saturating_sub(n);
            }
            'E' => {
                self.wrap_pending = false;
                let n = param_or(params, 0, 1);
                self.cursor_row = (self.cursor_row + n).min(self.rows - 1);
                self.cursor_col = 0;
            }
            'F' => {
                self.wrap_pending = false;
                let n = param_or(params, 0, 1);
                self.cursor_row = self.cursor_row.saturating_sub(n);
                self.cursor_col = 0;
            }
            'G' | '`' => {
                self.wrap_pending = false;
                let col = param_or(params, 0, 1).saturating_sub(1);
                self.cursor_col = col.min(self.cols - 1);
            }
            'd' => {
                self.wrap_pending = false;
                let row = param_or(params, 0, 1).saturating_sub(1);
                self.cursor_row = row.min(self.rows - 1);
            }
            'H' | 'f' => {
                self.wrap_pending = false;
                let row = param_or(params, 0, 1).saturating_sub(1);
                let col = param_or(params, 1, 1).saturating_sub(1);
                self.cursor_row = row.min(self.rows - 1);
                self.cursor_col = col.min(self.cols - 1);
            }
            'J' => {
                let mode = param_raw(params, 0, 0);
                let blank = self.blank_cell();
                match mode {
                    0 => {
                        for c in self.cursor_col..self.cols {
                            self.cells[self.cursor_row][c] = blank;
                        }
                        for r in (self.cursor_row + 1)..self.rows {
                            self.cells[r].fill(blank);
                        }
                    }
                    1 => {
                        for r in 0..self.cursor_row {
                            self.cells[r].fill(blank);
                        }
                        for c in 0..=self.cursor_col.min(self.cols - 1) {
                            self.cells[self.cursor_row][c] = blank;
                        }
                    }
                    2 => {
                        for r in 0..self.rows {
                            self.cells[r].fill(blank);
                        }
                    }
                    3 => {
                        for r in 0..self.rows {
                            self.cells[r].fill(blank);
                        }
                        self.scrollback.clear();
                        self.scroll_offset = 0;
                        self.selection = None;
                    }
                    _ => {}
                }
            }
            'K' => {
                let mode = param_raw(params, 0, 0);
                let blank = self.blank_cell();
                let row = &mut self.cells[self.cursor_row];
                match mode {
                    0 => row[self.cursor_col..self.cols].fill(blank),
                    1 => {
                        let end = self.cursor_col.min(self.cols - 1);
                        row[..=end].fill(blank);
                    }
                    2 => row.fill(blank),
                    _ => {}
                }
            }
            'L' => {
                let n = param_or(params, 0, 1);
                if self.cursor_row >= self.scroll_top && self.cursor_row <= self.scroll_bottom {
                    self.scroll_down_region(self.cursor_row, self.scroll_bottom, n);
                }
            }
            'M' => {
                let n = param_or(params, 0, 1);
                if self.cursor_row >= self.scroll_top && self.cursor_row <= self.scroll_bottom {
                    self.scroll_up_region(self.cursor_row, self.scroll_bottom, n);
                }
            }
            '@' => {
                let n = param_or(params, 0, 1).min(self.cols - self.cursor_col);
                let blank = self.blank_cell();
                let row = &mut self.cells[self.cursor_row];
                for _ in 0..n {
                    row.pop();
                    row.insert(self.cursor_col, blank);
                }
            }
            'P' => {
                let n = param_or(params, 0, 1).min(self.cols - self.cursor_col);
                let blank = self.blank_cell();
                let row = &mut self.cells[self.cursor_row];
                for _ in 0..n {
                    row.remove(self.cursor_col);
                    row.push(blank);
                }
            }
            'X' => {
                let n = param_or(params, 0, 1).min(self.cols - self.cursor_col);
                let blank = self.blank_cell();
                let row = &mut self.cells[self.cursor_row];
                row[self.cursor_col..(self.cursor_col + n)].fill(blank);
            }
            'S' => {
                let n = param_or(params, 0, 1);
                self.scroll_up_region(self.scroll_top, self.scroll_bottom, n);
            }
            'T' => {
                let n = param_or(params, 0, 1);
                self.scroll_down_region(self.scroll_top, self.scroll_bottom, n);
            }
            'r' => {
                let top = param_or(params, 0, 1).saturating_sub(1);
                let bottom = param_or(params, 1, self.rows)
                    .saturating_sub(1)
                    .min(self.rows - 1);
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows - 1;
                }
                self.cursor_row = 0;
                self.cursor_col = 0;
                self.wrap_pending = false;
            }
            's' => {
                self.saved_cursor = Some(SavedCursor {
                    row: self.cursor_row,
                    col: self.cursor_col,
                    fg: self.fg,
                    bg: self.bg,
                    flags: self.flags,
                });
            }
            'u' => {
                if let Some(sc) = self.saved_cursor {
                    self.cursor_row = sc.row.min(self.rows - 1);
                    self.cursor_col = sc.col.min(self.cols - 1);
                    self.fg = sc.fg;
                    self.bg = sc.bg;
                    self.flags = sc.flags;
                    self.wrap_pending = false;
                }
            }
            'm' => self.apply_sgr(params),
            'n' => {
                let mode = param_raw(params, 0, 0);
                if self.outgoing_responses.len() < 64 {
                    if mode == 6 {
                        let resp = format!("\x1b[{};{}R", self.cursor_row + 1, self.cursor_col + 1);
                        self.outgoing_responses.push(resp.into_bytes());
                    } else if mode == 5 {
                        self.outgoing_responses.push(b"\x1b[0n".to_vec());
                    }
                }
            }
            'c' if intermediates.is_empty() => {
                if self.outgoing_responses.len() < 64 {
                    self.outgoing_responses.push(b"\x1b[?62;c".to_vec());
                }
            }
            'q' if intermediates == *b" " => {
                // DECSCUSR: CSI Ps SP q (0=default, 1/2=block, 3/4=underline, 5/6=beam)
                let ps = param_or(params, 0, 0) as u8;
                self.cursor_shape_override = if ps == 0 { None } else { Some(ps) };
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        let pending_osc = self.pending_osc.take();
        if byte == b'\\' && intermediates.is_empty() {
            // ST: the OSC string before it is complete.
            if let Some(effect) = pending_osc {
                self.apply_osc(effect);
            }
            return;
        }
        // With an intermediate it is another command (`ESC # 8` DECALN, `ESC ( 7` charset
        // designation), not save/restore cursor, index or reset.
        if !intermediates.is_empty() {
            return;
        }
        match byte {
            b'7' => {
                self.saved_cursor = Some(SavedCursor {
                    row: self.cursor_row,
                    col: self.cursor_col,
                    fg: self.fg,
                    bg: self.bg,
                    flags: self.flags,
                });
            }
            b'8' => {
                if let Some(sc) = self.saved_cursor {
                    self.cursor_row = sc.row.min(self.rows - 1);
                    self.cursor_col = sc.col.min(self.cols - 1);
                    self.fg = sc.fg;
                    self.bg = sc.bg;
                    self.flags = sc.flags;
                    self.wrap_pending = false;
                }
            }
            b'D' => self.linefeed(),
            b'E' => {
                self.cursor_col = 0;
                self.linefeed();
            }
            b'M' => self.reverse_index(),
            b'c' => {
                let (c, r, sb) = (self.cols, self.rows, self.max_scrollback);
                *self = TerminalGrid::new(c, r);
                self.max_scrollback = sb;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(grid: &mut TerminalGrid, data: &[u8]) {
        let mut parser = new_parser();
        parser.advance(grid, data);
    }

    #[test]
    fn handles_ansi_colors_cursor_and_title() {
        let mut grid = TerminalGrid::new(40, 10);
        feed(
            &mut grid,
            b"\x1b]0;VEXEL Shell\x07\x1b[1;38;2;76;139;245mHello\x1b[0m World",
        );
        assert_eq!(grid.title, "VEXEL Shell");
        assert_eq!(grid.cells[0][0].ch, 'H');
        assert!(grid.cells[0][0].flags.bold);
        assert_eq!(grid.cells[0][0].fg, TermColor::Rgb(76, 139, 245));
        assert_eq!(grid.cells[0][6].ch, 'W');
        assert!(!grid.cells[0][6].flags.bold);
    }

    #[test]
    fn ignores_csi_with_unknown_intermediates() {
        let mut grid = TerminalGrid::new(20, 4);
        feed(&mut grid, b"ab\x1b[s\x1b[>4;1m\x1b[>1u\x1b[<u\x1b[=1;1uX");
        assert_eq!(grid.cells[0][2].ch, 'X');
        assert!(!grid.cells[0][2].flags.underline);
        assert!(!grid.cells[0][2].flags.bold);
    }

    #[test]
    fn handles_alt_screen_and_selection() {
        let mut grid = TerminalGrid::new(20, 4);
        feed(&mut grid, b"Primary Line");
        feed(&mut grid, b"\x1b[?1049hAlt Screen");
        assert!(grid.is_alt_screen());
        assert_eq!(grid.cells[0][0].ch, 'A');
        feed(&mut grid, b"\x1b[?1049l");
        assert!(!grid.is_alt_screen());
        assert_eq!(grid.cells[0][0].ch, 'P');

        grid.selection = Some((GridPos { row: 0, col: 0 }, GridPos { row: 0, col: 6 }));
        assert_eq!(grid.extract_selected_text().as_deref(), Some("Primary"));
    }

    #[test]
    fn wide_chars_take_two_cells() {
        let mut grid = TerminalGrid::new(10, 3);
        feed(&mut grid, "a日b\u{301}c".as_bytes());
        assert_eq!(grid.cells[0][0].ch, 'a');
        assert_eq!(grid.cells[0][1].ch, '日');
        assert_eq!(grid.cells[0][2].ch, WIDE_SPACER);
        assert_eq!(grid.cells[0][3].ch, 'b');
        // combining accent takes no cell
        assert_eq!(grid.cells[0][4].ch, 'c');
        assert_eq!(grid.cursor_col, 5);

        grid.selection = Some((GridPos { row: 0, col: 0 }, GridPos { row: 0, col: 4 }));
        assert_eq!(grid.extract_selected_text().as_deref(), Some("a日bc"));

        // overwriting the right half blanks the orphaned left half
        feed(&mut grid, b"\x1b[1;3HX");
        assert_eq!(grid.cells[0][1].ch, ' ');
        assert_eq!(grid.cells[0][2].ch, 'X');
    }

    #[test]
    fn wide_char_in_last_column_wraps_whole() {
        let mut grid = TerminalGrid::new(10, 3); // grids have at least 10 columns
        feed(&mut grid, "abcdefghi😀".as_bytes());
        assert_eq!(grid.cells[0][9].ch, ' ');
        assert_eq!(grid.cells[1][0].ch, '😀');
        assert_eq!(grid.cells[1][1].ch, WIDE_SPACER);
        assert_eq!((grid.cursor_row, grid.cursor_col), (1, 2));
    }

    /// Deterministic pseudo-random stream of escape-sequence fragments, with resizes in
    /// between: whatever a program prints, the grid must neither panic nor leave the cursor
    /// or a row outside its bounds.
    #[test]
    fn hostile_output_never_panics() {
        let fragments: &[&[u8]] = &[
            b"\x1b[",
            b"\x1b[",
            b"\x1b[?",
            b"\x1b]",
            b"\x1b",
            b"\x1b(",
            b"\x1b#",
            b";",
            b";",
            b":",
            b"65535",
            b"0",
            b"1",
            b"2",
            b"3",
            b"5",
            b"9",
            b"38",
            b"48",
            b"58",
            b"h",
            b"l",
            b"r",
            b"H",
            b"J",
            b"K",
            b"L",
            b"M",
            b"@",
            b"P",
            b"X",
            b"S",
            b"T",
            b"A",
            b"B",
            b"C",
            b"D",
            b"E",
            b"F",
            b"G",
            b"d",
            b"m",
            b"n",
            b"c",
            b"s",
            b"u",
            b"\r",
            b"\n",
            b"\t",
            b"\x08",
            "\u{65e5}".as_bytes(),
            "\u{1f600}".as_bytes(),
            "e\u{301}".as_bytes(),
            b"abc",
            b"1049",
            b"47",
            b"1047",
            b"7",
            b"8",
            b"25",
            b"\x1bM",
            b"\x1bD",
            b"\x1bE",
            b"\x1bc",
            b"\x1b7",
            b"\x1b8",
            b"\x07",
            b" q",
            b"\x1bP",
            b"\x1b\\",
            b"\x18",
            b"\xff\xfe",
            b"\x9b",
            b"xxxxxxxxxxxxxxxxxxxxxxxx",
        ];
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut grid = TerminalGrid::new(20, 6);
        grid.set_max_scrollback(500);
        let mut parser = new_parser();
        for round in 0..20_000 {
            let frag = fragments[(next() % fragments.len() as u64) as usize];
            parser.advance(&mut grid, frag);
            if round % 97 == 0 {
                let cols = (next() % 40) as usize;
                let rows = (next() % 12) as usize;
                grid.resize(cols, rows);
            }
            assert!(grid.cursor_row < grid.rows && grid.cursor_col < grid.cols);
            assert_eq!(grid.cells.len(), grid.rows);
            assert!(grid.cells.iter().all(|r| r.len() == grid.cols));
            assert!(grid.scrollback.len() <= grid.max_scrollback);
            assert!(grid.scroll_offset <= grid.scrollback.len());
            assert!(grid.outgoing_responses.len() <= 64);
            grid.outgoing_responses.clear();
        }
    }

    #[test]
    fn oversized_title_is_truncated() {
        let mut grid = TerminalGrid::new(20, 4);
        let mut seq = b"\x1b]2;".to_vec();
        seq.extend(std::iter::repeat_n(b'x', 100_000));
        seq.push(0x07);
        feed(&mut grid, &seq);
        assert_eq!(grid.title.chars().count(), MAX_TITLE_CHARS);
    }

    fn row_text(grid: &TerminalGrid, row: usize) -> String {
        let text: String = grid.cells[row].iter().map(|c| c.ch).collect();
        text.trim_end().to_string()
    }

    #[test]
    fn endless_osc_string_is_capped_and_skipped_to_its_terminator() {
        // The OSC buffer is part of the parser itself: there is nothing that could grow.
        assert!(std::mem::size_of::<TermParser>() < MAX_OSC_BYTES + 1024);

        let mut grid = TerminalGrid::new(20, 4);
        let mut parser = new_parser();
        parser.advance(&mut grid, b"\x1b]2;");
        let chunk = [b'x'; 64 * 1024];
        for _ in 0..128 {
            parser.advance(&mut grid, &chunk);
        }
        assert_eq!(grid.title, "vexel-term", "no terminator yet");
        assert_eq!(row_text(&grid, 0), "", "nothing of it reaches the screen");
        parser.advance(&mut grid, b"\x07ok");
        assert_eq!(grid.title, "x".repeat(MAX_TITLE_CHARS));
        assert_eq!(row_text(&grid, 0), "ok");

        // Cut in the middle of a multi-byte character: the whole characters still count.
        let mut seq = b"\x1b]0;a".to_vec();
        seq.extend("ä".repeat(MAX_OSC_BYTES).as_bytes());
        seq.extend(b"\x1b\\");
        feed(&mut grid, &seq);
        assert_eq!(grid.title.chars().count(), MAX_TITLE_CHARS);
        assert!(grid.title.starts_with("aää"));
    }

    #[test]
    fn osc_string_counts_only_with_its_terminator() {
        let mut grid = TerminalGrid::new(20, 4);
        feed(&mut grid, b"\x1b]2;bell\x07");
        assert_eq!(grid.title, "bell");
        feed(&mut grid, b"\x1b]0;st; with; semicolons\x1b\\");
        assert_eq!(grid.title, "st; with; semicolons");

        // CAN and SUB cancel the string; the text after them is printed.
        feed(&mut grid, b"\x1b]2;can\x18a\x1b]2;sub\x1ab");
        assert_eq!(grid.title, "st; with; semicolons");
        assert_eq!(row_text(&grid, 0), "ab");

        // ESC without `\` cancels it and starts the next sequence.
        feed(&mut grid, b"\x1b]2;esc\x1b[1mc");
        assert_eq!(grid.title, "st; with; semicolons");
        assert_eq!(grid.cells[0][2].ch, 'c');
        assert!(grid.cells[0][2].flags.bold);
        // A later, unrelated ST does not revive it.
        feed(&mut grid, b"\x1b\\\x1b]2;esc\x1b]2;next\x1b\\");
        assert_eq!(grid.title, "next");

        // The same when the string was over-long.
        for end in [&b"\x18"[..], b"\x1a", b"\x1b[0m"] {
            let mut seq = b"\x1b]2;".to_vec();
            seq.extend(std::iter::repeat_n(b'y', 3 * MAX_OSC_BYTES));
            seq.extend(end);
            feed(&mut grid, &seq);
            assert_eq!(grid.title, "next");
        }
        feed(&mut grid, b"d");
        assert_eq!(row_text(&grid, 0), "abcd");
    }

    #[test]
    fn dcs_strings_are_dropped_whatever_their_length() {
        let mut grid = TerminalGrid::new(20, 4);
        let mut parser = new_parser();
        parser.advance(&mut grid, b"\x1bP1$q");
        let chunk = [b'q'; 64 * 1024];
        for _ in 0..64 {
            parser.advance(&mut grid, &chunk);
        }
        // BEL is data inside a DCS string, not its end.
        parser.advance(&mut grid, b"\x07still inside");
        assert_eq!(row_text(&grid, 0), "");
        assert_eq!(grid.bell_count, 0);
        parser.advance(&mut grid, b"\x1b\\a");
        assert_eq!(row_text(&grid, 0), "a");

        // CAN, SUB and a new escape sequence end it early.
        parser.advance(&mut grid, b"\x1bPqxxx\x18b\x1bPqxxx\x1ac\x1bPqxxx\x1b[1md");
        assert_eq!(row_text(&grid, 0), "abcd");
        assert!(grid.cells[0][3].flags.bold);
        assert!(!grid.cells[0][2].flags.bold);
        assert_eq!(grid.title, "vexel-term");
    }

    #[test]
    fn sos_pm_and_apc_strings_are_skipped_whatever_their_length() {
        let chunk = [b'z'; 64 * 1024];
        for intro in [&b"\x1bX"[..], b"\x1b^", b"\x1b_"] {
            let mut grid = TerminalGrid::new(20, 4);
            let mut parser = new_parser();
            parser.advance(&mut grid, intro);
            for _ in 0..64 {
                parser.advance(&mut grid, &chunk);
            }
            parser.advance(&mut grid, b"\x07\r\nstill inside");
            assert_eq!(row_text(&grid, 0), "");
            assert_eq!((grid.cursor_row, grid.cursor_col), (0, 0));
            parser.advance(&mut grid, b"\x1b\\a");
            assert_eq!(row_text(&grid, 0), "a");

            parser.advance(&mut grid, intro);
            parser.advance(&mut grid, b"Gxxx\x18b");
            parser.advance(&mut grid, intro);
            parser.advance(&mut grid, b"xxx\x1ac");
            parser.advance(&mut grid, intro);
            parser.advance(&mut grid, b"xxx\x1b[1md");
            assert_eq!(row_text(&grid, 0), "abcd");
            assert!(grid.cells[0][3].flags.bold);
            assert_eq!(grid.title, "vexel-term");
        }
    }

    #[test]
    fn sgr_underline_styles_and_underline_colour() {
        let mut grid = TerminalGrid::new(20, 4);
        feed(&mut grid, b"\x1b[4:3ma\x1b[4:0mb");
        assert!(grid.cells[0][0].flags.underline);
        assert!(!grid.cells[0][1].flags.underline);
        // Underline colour in both notations must not leak into other attributes.
        feed(
            &mut grid,
            b"\x1b[1;31m\x1b[58;2;255;0;0mc\x1b[58:5:9md\x1b[58;5;4me",
        );
        for col in 2..5 {
            let cell = grid.cells[0][col];
            assert!(cell.flags.bold, "col {col}");
            assert!(!cell.flags.dim && !cell.flags.underline, "col {col}");
            assert_eq!(cell.fg, TermColor::Indexed(1), "col {col}");
        }
    }

    #[test]
    fn esc_with_intermediate_is_not_a_cursor_command() {
        let mut grid = TerminalGrid::new(20, 4);
        feed(&mut grid, b"\x1b[2;3H\x1b7\x1b[1;1Hab");
        // DECALN and charset designations end in the same bytes as DECRC / RIS.
        feed(&mut grid, b"\x1b#8\x1b(7\x1b(c\x1b)M");
        assert_eq!((grid.cursor_row, grid.cursor_col), (0, 2));
        assert_eq!(grid.cells[0][0].ch, 'a');
        feed(&mut grid, b"\x1b8");
        assert_eq!((grid.cursor_row, grid.cursor_col), (1, 2));
    }

    #[test]
    fn selection_stays_on_its_text_while_output_scrolls() {
        let mut grid = TerminalGrid::new(20, 4);
        grid.set_max_scrollback(500);
        feed(&mut grid, b"one\r\ntwo\r\nthree\r\nfour");
        // "two" on screen row 1, selected like a drag would.
        let a = grid.abs_pos(GridPos { row: 1, col: 0 });
        let b = grid.abs_pos(GridPos { row: 1, col: 2 });
        grid.selection = Some((a, b));
        assert!(grid.is_selected(1, 1));

        // Three more lines push "two" into the scrollback.
        feed(&mut grid, b"\r\nfive\r\nsix\r\nseven");
        assert_eq!(grid.extract_selected_text().as_deref(), Some("two"));
        assert!(
            !grid.is_selected(1, 1),
            "highlight stayed on the screen row"
        );
        // Scrolled back, the highlight is where the text is now.
        grid.scroll_view(3);
        assert!(grid.is_selected(1, 1));
        grid.scroll_view(-3);

        // A selection can span scrollback and screen.
        let end = grid.abs_pos(GridPos { row: 3, col: 4 });
        grid.selection = Some((a, end));
        assert_eq!(
            grid.extract_selected_text().as_deref(),
            Some("two\nthree\nfour\nfive\nsix\nseven")
        );
    }

    #[test]
    fn selection_follows_when_the_scrollback_drops_lines() {
        let mut grid = TerminalGrid::new(20, 4);
        grid.set_max_scrollback(500);
        for i in 0..503 {
            feed(&mut grid, format!("line {i}\r\n").as_bytes());
        }
        assert_eq!(grid.scrollback.len(), 500);
        // Select "line 502" (last written line, screen row 2) and the oldest line.
        let newest = grid.abs_pos(GridPos { row: 2, col: 0 });
        grid.selection = Some((
            newest,
            GridPos {
                row: newest.row,
                col: 7,
            },
        ));
        assert_eq!(grid.extract_selected_text().as_deref(), Some("line 502"));
        feed(&mut grid, b"a\r\nb\r\nc\r\n");
        assert_eq!(grid.extract_selected_text().as_deref(), Some("line 502"));

        grid.selection = Some((GridPos { row: 0, col: 0 }, GridPos { row: 0, col: 3 }));
        feed(&mut grid, b"d\r\n");
        assert_eq!(grid.selection, None, "its line left the scrollback");
        feed(&mut grid, b"\x1b[3J");
        assert_eq!(grid.scrollback.len(), 0);
    }

    #[test]
    fn encodes_mouse_press_drag_and_release() {
        let mut grid = TerminalGrid::new(40, 10);
        assert_eq!(grid.encode_mouse_event(0, 4, 2, true, 0), None);
        feed(&mut grid, b"\x1b[?1002h\x1b[?1006h");
        let seq = |g: &TerminalGrid, code, press| {
            String::from_utf8(g.encode_mouse_event(code, 4, 2, press, 0).unwrap()).unwrap()
        };
        assert_eq!(seq(&grid, 0, true), "\x1b[<0;5;3M");
        assert_eq!(seq(&grid, 32, true), "\x1b[<32;5;3M"); // drag with the left button
        assert_eq!(seq(&grid, 0, false), "\x1b[<0;5;3m");
        feed(&mut grid, b"\x1b[?1006l");
        // Legacy encoding: button + 32, release is button 3.
        assert_eq!(
            grid.encode_mouse_event(32, 4, 2, true, 0).unwrap(),
            b"\x1b[M@%#"
        );
        assert_eq!(
            grid.encode_mouse_event(0, 4, 2, false, 0).unwrap(),
            b"\x1b[M#%#"
        );
    }

    #[test]
    fn searches_scrollback_and_extracts_urls() {
        let mut grid = TerminalGrid::new(60, 4);
        feed(
            &mut grid,
            b"Visit https://vexel.dev/docs, right now!\r\nline 2\r\nline 3\r\nline 4\r\nline 5 vexel\r\nline 6\r\n",
        );
        let matches = grid.search("VEXEL");
        assert_eq!(matches.len(), 2);
        grid.scroll_to_abs_line(matches[0].abs_line);
        assert!(grid.scroll_offset > 0);
        // Line 0 in scrollback should now be visible at row 0
        let url = grid.extract_url_at(0, 12);
        assert_eq!(url.as_deref(), Some("https://vexel.dev/docs"));
    }
}
