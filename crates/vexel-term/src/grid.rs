use std::collections::{HashMap, VecDeque};

use vte::{Params, Perform};

use crate::compose::compose;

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
    /// The character, or a placeholder for several in one cell: [`TerminalGrid::glyph`] is
    /// what to draw for it, [`Clusters::push_text`] what it stands for.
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

/// One row of the screen or of the scrollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    cells: Vec<Cell>,
    /// The line goes on in the next row: the terminal broke it at the right margin (soft
    /// wrap), the program did not end it. A change of width joins such rows again.
    pub wrapped: bool,
    /// The last cell of this wrapped row is padding: a double-width character did not fit
    /// there and went to the next row whole.
    pub wrap_pad: bool,
}

impl Row {
    fn blank(cols: usize) -> Self {
        Self {
            cells: vec![Cell::default(); cols],
            wrapped: false,
            wrap_pad: false,
        }
    }

    /// Makes the row `cols` cells of `blank` and a line of its own.
    fn reset(&mut self, cols: usize, blank: Cell) {
        self.cells.clear();
        self.cells.resize(cols, blank);
        self.end_line();
    }

    /// The row no longer continues in the next one (its end was erased or overwritten).
    fn end_line(&mut self) {
        self.wrapped = false;
        self.wrap_pad = false;
    }

    /// An edit boundary between the two cells of a wide glyph erases both.
    fn clear_split_glyph(&mut self, boundary: usize, blank: Cell) {
        if boundary > 0
            && self
                .cells
                .get(boundary)
                .is_some_and(|c| c.ch == WIDE_SPACER)
        {
            self.cells[boundary - 1..=boundary].fill(blank);
        }
    }

    fn erase(&mut self, range: std::ops::Range<usize>, blank: Cell) {
        self.clear_split_glyph(range.start, blank);
        self.clear_split_glyph(range.end, blank);
        if range.end == self.cells.len() {
            self.end_line();
        }
        self.cells[range].fill(blank);
    }

    /// Nothing was ever written here.
    fn is_blank(&self) -> bool {
        !self.wrapped && self.cells.iter().all(|c| *c == Cell::default())
    }
}

impl std::ops::Deref for Row {
    type Target = Vec<Cell>;
    fn deref(&self) -> &Vec<Cell> {
        &self.cells
    }
}

impl std::ops::DerefMut for Row {
    fn deref_mut(&mut self) -> &mut Vec<Cell> {
        &mut self.cells
    }
}

/// A position to find again after [`reflow_rows`].
#[derive(Debug, Clone, Copy)]
struct ReflowPoint {
    /// Index of the row: among the rows fed in, afterwards among the rows put out.
    row: usize,
    /// Cell within the row. One past the last cell is a cursor whose wrap is pending.
    col: usize,
    /// Result only: `col` is the last column and the wrap is pending.
    pending: bool,
}

/// Re-wraps `rows` to `new_cols` columns and appends them to `out`.
///
/// Rows flagged [`Row::wrapped`] are joined with the row after them and broken again at
/// the new width; a line the program ended stays a line. Double-width characters are
/// never split. `points` are moved along with the cells they are on.
///
/// One pass over the rows; only lines that are wrapped or no longer fit are copied.
fn reflow_rows(
    rows: impl Iterator<Item = Row>,
    new_cols: usize,
    points: &mut [ReflowPoint],
    out: &mut VecDeque<Row>,
) {
    debug_assert!(new_cols >= 2, "a double-width character needs two columns");
    let blank = Cell::default();
    let wanted: Vec<ReflowPoint> = points.to_vec();
    let mut rows = rows.enumerate().peekable();
    // The cells of one logical line, the points on it (index, offset) and where its new
    // rows start.
    let mut line: Vec<Cell> = Vec::new();
    let mut on_line: Vec<(usize, usize)> = Vec::new();
    let mut starts: Vec<usize> = Vec::new();

    while let Some((mut idx, mut row)) = rows.next() {
        // A line of one row that fits (nearly all of them): keep the row as it is.
        let fits = !row.wrapped
            && row.iter().skip(new_cols).all(|c| *c == blank)
            && wanted.iter().all(|p| p.row != idx || p.col < new_cols);
        if fits {
            for (point, old) in points.iter_mut().zip(&wanted) {
                if old.row == idx {
                    *point = ReflowPoint {
                        row: out.len(),
                        ..*old
                    };
                }
            }
            row.resize(new_cols, blank);
            row.end_line();
            out.push_back(row);
            continue;
        }

        line.clear();
        on_line.clear();
        loop {
            let last = !row.wrapped || rows.peek().is_none();
            let mut take = row.len();
            if last {
                // Unwritten cells at the end of the line are not part of it.
                while take > 0 && row[take - 1] == blank {
                    take -= 1;
                }
            } else if row.wrap_pad {
                take = take.saturating_sub(1);
            }
            for (i, old) in wanted.iter().enumerate() {
                if old.row == idx {
                    // The cursor may stand behind the end of the line.
                    let col = if last { old.col } else { old.col.min(take) };
                    on_line.push((i, line.len() + col));
                }
            }
            line.extend_from_slice(&row[..take]);
            if last {
                break;
            }
            match rows.next() {
                Some(next) => (idx, row) = next,
                None => break,
            }
        }
        let reach = on_line.iter().map(|&(_, off)| off).max().unwrap_or(0);
        if line.len() < reach {
            line.resize(reach, blank);
        }

        starts.clear();
        let first_out = out.len();
        let mut start = 0;
        loop {
            starts.push(start);
            let mut new_row = Row {
                cells: Vec::with_capacity(new_cols),
                wrapped: false,
                wrap_pad: false,
            };
            let mut end = line.len();
            if end - start > new_cols {
                end = start + new_cols;
                new_row.wrapped = true;
                // A double-width character does not straddle the margin: it goes to the
                // next row whole and leaves a padding cell behind.
                if line[end].ch == WIDE_SPACER {
                    end -= 1;
                    new_row.wrap_pad = true;
                }
            }
            new_row.cells.extend_from_slice(&line[start..end]);
            new_row.cells.resize(new_cols, blank);
            let done = !new_row.wrapped;
            out.push_back(new_row);
            if done {
                break;
            }
            start = end;
        }
        for &(i, off) in &on_line {
            let k = starts.partition_point(|&s| s <= off) - 1;
            let col = off - starts[k];
            // Behind a full last row: the cursor waits at the margin.
            points[i] = ReflowPoint {
                row: first_out + k,
                col: col.min(new_cols - 1),
                pending: col >= new_cols,
            };
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct SavedCursor {
    row: usize,
    col: usize,
    wrap_pending: bool,
    fg: TermColor,
    bg: TermColor,
    flags: CellFlags,
    charsets: Charsets,
}

/// The two character sets a program can switch between (ISO 2022): `ESC (` and `ESC )` say
/// what G0 and G1 are, SI and SO select one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Charsets {
    /// G0 and G1: is it the DEC line drawing set (`0`)? Every other set counts as Unicode.
    line_drawing: [bool; 2],
    /// SO: G1 is in use.
    shifted_out: bool,
}

impl Charsets {
    /// The character that `c` stands for in the active set.
    fn map(&self, c: char) -> char {
        if self.line_drawing[usize::from(self.shifted_out)] {
            dec_line_drawing(c)
        } else {
            c
        }
    }
}

/// DEC Special Graphics (`ESC ( 0`), as xterm shows it. ncurses programs draw their frames
/// with it (`acsc` in the terminal description).
fn dec_line_drawing(c: char) -> char {
    match c {
        '_' => '\u{a0}',
        '`' => '◆',
        'a' => '▒',
        'b' => '␉',
        'c' => '␌',
        'd' => '␍',
        'e' => '␊',
        'f' => '°',
        'g' => '±',
        'h' => '␤',
        'i' => '␋',
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'o' => '⎺',
        'p' => '⎻',
        'q' => '─',
        'r' => '⎼',
        's' => '⎽',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'y' => '≤',
        'z' => '≥',
        '{' => 'π',
        '|' => '≠',
        '}' => '£',
        '~' => '·',
        _ => c,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    /// Absolute line index across `scrollback` (0..scrollback.len()) + `cells` (scrollback.len()..)
    pub abs_line: usize,
    pub col_start: usize,
    /// Line of the last character: a match can go over the right margin into the next row.
    pub end_line: usize,
    pub col_end: usize, // exclusive, in `end_line`
}

impl SearchMatch {
    /// The matched columns of row `abs_line`.
    pub fn cols_in(&self, abs_line: usize) -> Option<std::ops::Range<usize>> {
        if !(self.abs_line..=self.end_line).contains(&abs_line) {
            return None;
        }
        let start = if abs_line == self.abs_line {
            self.col_start
        } else {
            0
        };
        let end = if abs_line == self.end_line {
            self.col_end
        } else {
            usize::MAX
        };
        Some(start..end)
    }
}

/// `c` for comparing without regard to case, umlauts included.
fn fold_case(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    // One character for one: 'İ' would become two.
    c.to_lowercase().next().unwrap_or(c)
}

/// `query` the way the cells of the grid are compared: one character per cell.
fn searchable(query: &str) -> Vec<char> {
    let mut out: Vec<char> = Vec::new();
    for c in query.chars() {
        if unicode_width::UnicodeWidthChar::width(c) == Some(0) {
            if let Some(last) = out.last_mut() {
                *last = compose(*last, c).unwrap_or(*last);
            }
        } else {
            out.push(c);
        }
    }
    out.into_iter().map(fold_case).collect()
}

/// The characters of `row` with their columns: no right halves of wide characters, and no
/// padding at the end of a wrapped row.
fn row_chars(row: &Row) -> impl Iterator<Item = (usize, char)> + '_ {
    let len = row.len() - usize::from(row.wrapped && row.wrap_pad);
    row[..len]
        .iter()
        .map(|c| c.ch)
        .enumerate()
        .filter(|&(_, ch)| ch != WIDE_SPACER)
}

/// Characters that share a cell: a letter and the combining marks the program sent after it.
///
/// Cells stay small and are copied around freely; such a cell holds a placeholder from
/// Unicode's last private plane instead of a character, and this table knows its text. The
/// text stays exactly what the program printed: a file name copied from the terminal must
/// still name the file. The table only grows, but there are few different clusters.
#[derive(Debug, Default)]
struct Clusters {
    list: Vec<Cluster>,
    index: HashMap<Box<str>, char>,
}

#[derive(Debug)]
struct Cluster {
    text: Box<str>,
    /// The one character that comes closest to it.
    glyph: char,
}

impl Clusters {
    const FIRST: u32 = 0x10_0000;
    const MAX: usize = 0xFFFE;
    /// Longest text in one cell, in bytes: some output piles marks up without end.
    const MAX_TEXT: usize = 32;

    fn is_placeholder(ch: char) -> bool {
        (Self::FIRST..Self::FIRST + Self::MAX as u32).contains(&(ch as u32))
    }

    fn get(&self, ch: char) -> Option<&Cluster> {
        if !Self::is_placeholder(ch) {
            return None;
        }
        self.list.get((ch as u32 - Self::FIRST) as usize)
    }

    /// The placeholder for `text`; `None` if the table is full.
    fn insert(&mut self, text: &str, glyph: char) -> Option<char> {
        if let Some(&ch) = self.index.get(text) {
            return Some(ch);
        }
        if self.list.len() >= Self::MAX {
            return None;
        }
        let ch = char::from_u32(Self::FIRST + self.list.len() as u32)?;
        self.list.push(Cluster {
            text: text.into(),
            glyph,
        });
        self.index.insert(text.into(), ch);
        Some(ch)
    }

    /// Appends what the cell content `ch` stands for.
    fn push_text(&self, ch: char, out: &mut String) {
        match self.get(ch) {
            Some(cluster) => out.push_str(&cluster.text),
            None => out.push(ch),
        }
    }

    /// The character to draw and to search for.
    fn glyph(&self, ch: char) -> char {
        self.get(ch).map_or(ch, |cluster| cluster.glyph)
    }

    /// The cell content for `ch` with `mark` added to it.
    fn with_mark(&mut self, ch: char, mark: char) -> Option<char> {
        let mut text = String::new();
        self.push_text(ch, &mut text);
        text.push(mark);
        if text.len() > Self::MAX_TEXT {
            return None;
        }
        let base = self.glyph(ch);
        self.insert(&text, compose(base, mark).unwrap_or(base))
    }
}

/// Zero-width characters that belong to the character before them. The others steer bidi and
/// line breaking or are invisible by design: a terminal has no use for them, and copied text
/// must not contain anything that was not to be seen.
fn joins_previous(c: char) -> bool {
    !matches!(c,
        '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
        | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
        | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// Rows looked at in each direction to put a wrapped URL together.
const MAX_URL_ROWS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GridPos {
    pub row: usize,
    pub col: usize,
}

pub struct TerminalGrid {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<Row>,
    pub scrollback: VecDeque<Row>,
    pub max_scrollback: usize,
    pub scroll_offset: usize,

    pub cursor_row: usize,
    pub cursor_col: usize,
    pub cursor_visible: bool,
    wrap_pending: bool,

    pub fg: TermColor,
    pub bg: TermColor,
    pub flags: CellFlags,
    charsets: Charsets,
    /// The last character printed and its width, for `CSI b` (REP).
    last_printed: Option<(char, usize)>,
    clusters: Clusters,

    scroll_top: usize,
    scroll_bottom: usize,

    saved_cursor: Option<SavedCursor>,
    alt_cells: Option<Vec<Row>>,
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

    /// Changes whenever the text may have changed; see [`TerminalGrid::touch`].
    revision: u64,
    /// How many of the oldest lines the scrollback has dropped so far.
    dropped_lines: usize,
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
            cells: vec![Row::blank(cols); rows],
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
            charsets: Charsets::default(),
            last_printed: None,
            clusters: Clusters::default(),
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
            revision: 0,
            dropped_lines: 0,
        }
    }

    /// The program printed something.
    pub fn touch(&mut self) {
        self.revision += 1;
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// A number for the line `abs_line` that stays the same while older lines are dropped.
    pub fn stable_line(&self, abs_line: usize) -> usize {
        self.dropped_lines + abs_line
    }

    pub fn is_alt_screen(&self) -> bool {
        self.alt_cells.is_some()
    }

    fn apply_osc(&mut self, effect: OscEffect) {
        match effect {
            OscEffect::Title(title) => self.title = title,
        }
    }

    /// Changes the size of the screen.
    ///
    /// A new width re-wraps the primary screen and its scrollback (see [`reflow_rows`]),
    /// also while the alternate screen covers it. The alternate screen itself is cut or
    /// padded: the program that owns it repaints on `SIGWINCH`.
    pub fn resize(&mut self, new_cols: usize, new_rows: usize) {
        let new_cols = new_cols.max(10);
        let new_rows = new_rows.max(2);
        if new_cols == self.cols && new_rows == self.rows {
            return;
        }
        self.touch();
        let old_cols = self.cols;

        // Bring the primary screen and its cursor to the front for its own resize.
        let alt = self.alt_cells.take().map(|primary| {
            let alt_cells = std::mem::replace(&mut self.cells, primary);
            let alt_cursor = (self.cursor_row, self.cursor_col, self.wrap_pending);
            let (row, col, pending) = match self.alt_saved_cursor {
                Some(sc) => (sc.row, sc.col, sc.wrap_pending),
                None => (self.last_used_row(), 0, false),
            };
            self.cursor_row = row.min(self.rows - 1);
            self.cursor_col = col.min(self.cols - 1);
            self.wrap_pending = pending;
            (alt_cells, alt_cursor)
        });

        if new_cols != old_cols {
            self.reflow(new_cols);
        }
        for row in self.set_row_count(new_rows) {
            self.push_scrollback(row);
        }

        if let Some((alt_cells, (row, col, pending))) = alt {
            if let Some(sc) = self.alt_saved_cursor.as_mut() {
                sc.row = self.cursor_row;
                sc.col = self.cursor_col;
                sc.wrap_pending = self.wrap_pending;
            }
            let primary = std::mem::replace(&mut self.cells, alt_cells);
            self.alt_cells = Some(primary);
            (self.cursor_row, self.cursor_col) = (row, col);
            self.wrap_pending = pending && new_cols == old_cols;
            for row in &mut self.cells {
                row.clear_split_glyph(new_cols, Cell::default());
                row.resize(new_cols, Cell::default());
                row.end_line();
            }
            // What leaves the alternate screen at the top is gone, it has no scrollback.
            self.set_row_count(new_rows);
        }

        self.cols = new_cols;
        self.rows = new_rows;
        self.cursor_col = self.cursor_col.min(new_cols - 1);
        self.cursor_row = self.cursor_row.min(new_rows - 1);
        self.scroll_top = 0;
        self.scroll_bottom = new_rows - 1;
        self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
        self.selection = None;
    }

    /// The last row of the screen that holds output; the rows below it were never used.
    fn last_used_row(&self) -> usize {
        self.cells.iter().rposition(|r| !r.is_blank()).unwrap_or(0)
    }

    /// Re-wraps scrollback and screen (`self.cells`, which must be the primary screen) to
    /// `new_cols` columns. The cursor stays on its character.
    ///
    /// Lines that need more rows first use the unused rows at the bottom of the screen;
    /// only then does the top of the screen move into the scrollback. Lines that need
    /// fewer rows pull it back, so the cursor keeps its screen row where it can.
    fn reflow(&mut self, new_cols: usize) {
        let sb_len = self.scrollback.len();
        let used = self.last_used_row().max(self.cursor_row) + 1;
        let mut points = [
            ReflowPoint {
                row: sb_len + self.cursor_row,
                col: self.cursor_col + usize::from(self.wrap_pending),
                pending: false,
            },
            // The first row of the screen.
            ReflowPoint {
                row: sb_len,
                col: 0,
                pending: false,
            },
            // The first row of the view, to keep a scrolled-back view where it is.
            ReflowPoint {
                row: sb_len - self.scroll_offset.min(sb_len),
                col: 0,
                pending: false,
            },
        ];
        let mut out = VecDeque::with_capacity(sb_len + self.rows);
        let rows = self.scrollback.drain(..).chain(self.cells.drain(..used));
        reflow_rows(rows, new_cols, &mut points, &mut out);
        let [cursor, screen_top, view_top] = points;

        let keeps_cursor_row = cursor.row.saturating_sub(self.cursor_row);
        let shows_last_row = out.len().saturating_sub(self.rows);
        let mut top = keeps_cursor_row.min(screen_top.row.max(shows_last_row));
        if out.len() > top + self.rows {
            // Output below the cursor would fall off the bottom: move up as far as the
            // cursor allows. More than a screenful below the cursor is cut off.
            top = (out.len() - self.rows).min(cursor.row);
            out.truncate(top + self.rows);
            if let Some(last) = out.back_mut() {
                last.end_line();
            }
        }
        let mut screen: Vec<Row> = out.split_off(top).into();
        screen.resize(self.rows, Row::blank(new_cols));
        self.cells = screen;
        self.scrollback = out;
        self.cursor_row = cursor.row - top;
        self.cursor_col = cursor.col;
        self.wrap_pending = cursor.pending;
        self.cols = new_cols;

        let dropped = self.scrollback.len().saturating_sub(self.max_scrollback);
        self.scrollback.drain(..dropped);
        if self.scroll_offset > 0 {
            let view_top = view_top.row.saturating_sub(dropped);
            self.scroll_offset = self.scrollback.len().saturating_sub(view_top);
        }
    }

    /// Gives `self.cells` `new_rows` rows. Rows that have to go are taken from below the
    /// cursor first; the ones that then still do not fit leave at the top and are returned.
    fn set_row_count(&mut self, new_rows: usize) -> Vec<Row> {
        let mut pushed = Vec::new();
        if new_rows >= self.cells.len() {
            self.cells.resize(new_rows, Row::blank(self.cols));
        } else {
            let push_top = self.cursor_row.saturating_sub(new_rows - 1);
            pushed = self.cells.drain(..push_top).collect();
            if self.cells.len() > new_rows {
                // What the last row went on with is cut off.
                self.cells.truncate(new_rows);
                self.cells[new_rows - 1].end_line();
            }
            self.cursor_row -= push_top;
        }
        pushed
    }

    /// What erasing leaves behind: the current background, but not the text colour. A program
    /// that prints in green must not turn empty cells into content (see [`reflow_rows`]).
    fn blank_cell(&self) -> Cell {
        Cell {
            bg: self.bg,
            ..Cell::default()
        }
    }

    pub fn set_max_scrollback(&mut self, limit: usize) {
        self.max_scrollback = limit.clamp(500, 50_000);
        while self.scrollback.len() > self.max_scrollback {
            self.touch();
            self.scrollback.pop_front();
            self.lines_dropped(1);
        }
        self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
    }

    /// The oldest `n` scrollback lines are gone: every absolute line index moved down by
    /// `n`. Keeps the selection on its text and cuts off what was dropped.
    fn lines_dropped(&mut self, n: usize) {
        self.dropped_lines += n;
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

    fn push_scrollback(&mut self, line: Row) {
        while self.scrollback.len() >= self.max_scrollback {
            self.scrollback.pop_front();
            self.lines_dropped(1);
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

    /// The character to draw for the content `ch` of a cell.
    pub fn glyph(&self, ch: char) -> char {
        self.clusters.glyph(ch)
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
        let (mut start, mut end) = if a <= b { (a, b) } else { (b, a) };
        // A wide glyph is one selectable character, even if a drag starts on
        // the trailing cell or ends on the leading cell.
        let spacer = |row: usize, col: usize| {
            self.row_at_abs(row)
                .and_then(|line| line.get(col))
                .is_some_and(|cell| cell.ch == WIDE_SPACER)
        };
        if start.col > 0 && spacer(start.row, start.col) {
            start.col -= 1;
        }
        if spacer(end.row, end.col.saturating_add(1)) {
            end.col += 1;
        }
        Some((start, end))
    }

    /// Selected columns of `row`, as an inclusive range.
    pub fn row_selection(&self, row: usize) -> Option<(usize, usize)> {
        let (start, end) = self.normalized_selection()?;
        // Selection rows are absolute lines; `row` is a row of the current view.
        let line = self.abs_line_for_visible_row(row);
        if line < start.row || line > end.row {
            return None;
        }
        let c0 = if line == start.row { start.col } else { 0 };
        let c1 = if line == end.row { end.col } else { usize::MAX };
        Some((c0, c1))
    }

    #[cfg(test)]
    pub fn is_selected(&self, vis_row: usize, col: usize) -> bool {
        self.row_selection(vis_row)
            .is_some_and(|(first, last)| first <= col && col <= last)
    }

    /// Converts a position in the current view into a selection position.
    pub fn abs_pos(&self, vis: GridPos) -> GridPos {
        GridPos {
            row: self.abs_line_for_visible_row(vis.row),
            col: vis.col,
        }
    }

    /// The row with absolute index `abs_line`, in the scrollback or on the screen.
    fn row_at_abs(&self, abs_line: usize) -> Option<&Row> {
        if self.is_alt_screen() {
            return self.cells.get(abs_line);
        }
        let sb_len = self.scrollback.len();
        if abs_line < sb_len {
            self.scrollback.get(abs_line)
        } else {
            self.cells.get(abs_line - sb_len)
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
            let Some(line) = self.row_at_abs(r) else {
                continue;
            };
            // A row the terminal wrapped goes on in the next one: no line break, and its
            // blanks are part of the text (all but the padding before a wide character).
            let continues = line.wrapped && r < end.row;
            let len = line.len() - usize::from(continues && line.wrap_pad);
            let c0 = if r == start.row { start.col } else { 0 };
            let c1 = if r == end.row {
                end.col.min(len.saturating_sub(1))
            } else {
                len.saturating_sub(1)
            };
            if c0 <= c1 && c0 < len {
                let mut raw = String::new();
                for cell in line[c0..=c1].iter().filter(|c| c.ch != WIDE_SPACER) {
                    self.clusters.push_text(cell.ch, &mut raw);
                }
                if continues {
                    out.push_str(&raw);
                } else {
                    out.push_str(raw.trim_end_matches(' '));
                }
            }
            if r < end.row && !continues {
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

    /// Searches scrollback + active screen case-insensitively and returns all matches. Rows the
    /// terminal wrapped are searched as the one line they are.
    pub fn search(&self, query: &str) -> Vec<SearchMatch> {
        let query = searchable(query.trim());
        if query.is_empty() {
            return Vec::new();
        }
        let mut results = Vec::new();
        // The characters of one line and where they are.
        let mut line: Vec<char> = Vec::new();
        let mut at: Vec<(u32, u32)> = Vec::new();

        let scrollback = (!self.is_alt_screen()).then_some(&self.scrollback);
        let rows = scrollback.into_iter().flatten().chain(&self.cells);
        for (abs_line, row) in rows.enumerate() {
            for (col, ch) in row_chars(row) {
                line.push(fold_case(self.clusters.glyph(ch)));
                at.push((abs_line as u32, col as u32));
            }
            if row.wrapped {
                continue;
            }
            let mut i = 0;
            while i + query.len() <= line.len() {
                if line[i] != query[0] || line[i..i + query.len()] != query[..] {
                    i += 1;
                    continue;
                }
                let (start, end) = (at[i], at[i + query.len() - 1]);
                let (end_line, last_col) = (end.0 as usize, end.1 as usize);
                let wide = self
                    .row_at_abs(end_line)
                    .and_then(|r| r.get(last_col + 1))
                    .is_some_and(|c| c.ch == WIDE_SPACER);
                results.push(SearchMatch {
                    abs_line: start.0 as usize,
                    col_start: start.1 as usize,
                    end_line,
                    col_end: last_col + 1 + usize::from(wide),
                });
                i += query.len();
            }
            line.clear();
            at.clear();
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

    /// Extracts an `http://`, `https://`, or `file://` URL under `(vis_row, col)`, if any. It
    /// may go over the right margin into the next rows.
    pub fn extract_url_at(&self, vis_row: usize, col: usize) -> Option<String> {
        let clicked = self.abs_line_for_visible_row(vis_row);
        if col >= self.row_at_abs(clicked)?.len() {
            return None;
        }
        let goes_on = |line: usize| self.row_at_abs(line).is_some_and(|r| r.wrapped);
        let mut first = clicked;
        while first > 0 && clicked - first < MAX_URL_ROWS && goes_on(first - 1) {
            first -= 1;
        }
        let mut chars: Vec<char> = Vec::new();
        let mut at = None;
        for line in first..=clicked + MAX_URL_ROWS {
            let row = self.row_at_abs(line)?;
            for (c, ch) in row_chars(row) {
                if line == clicked && c <= col {
                    at = Some(chars.len());
                }
                chars.push(ch);
            }
            if !row.wrapped {
                break;
            }
        }
        let at = at?;
        if chars[at].is_whitespace() {
            return None;
        }
        let mut start = at;
        while start > 0
            && !chars[start - 1].is_whitespace()
            && !matches!(chars[start - 1], '<' | '"' | '\'' | '(' | '[')
        {
            start -= 1;
        }
        let mut end = at + 1;
        while end < chars.len()
            && !chars[end].is_whitespace()
            && !matches!(chars[end], '>' | '"' | '\'' | ')')
        {
            end += 1;
        }
        let mut token = String::new();
        for &ch in &chars[start..end] {
            self.clusters.push_text(ch, &mut token);
        }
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
                    self.lines_dropped(1);
                    self.scrollback.pop_front()
                } else {
                    None
                };
                self.cells[top..=bottom].rotate_left(1);
                let mut new_row = recycled.take().unwrap_or_else(|| Row::blank(0));
                new_row.reset(self.cols, blank);
                let evicted = std::mem::replace(&mut self.cells[bottom], new_row);
                self.push_scrollback(evicted);
            }
        } else {
            self.cells[top..=bottom].rotate_left(n);
            for row in &mut self.cells[(bottom + 1 - n)..=bottom] {
                row.reset(self.cols, blank);
            }
            // The row above the region no longer continues in the region's first row.
            if top > 0 {
                self.cells[top - 1].end_line();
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
            row.reset(self.cols, blank);
        }
        // Neither the row above the new blank rows nor the region's last row continues
        // where it did.
        if top > 0 {
            self.cells[top - 1].end_line();
        }
        self.cells[bottom].end_line();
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

    fn save_cursor(&self) -> SavedCursor {
        SavedCursor {
            row: self.cursor_row,
            col: self.cursor_col,
            wrap_pending: self.wrap_pending,
            fg: self.fg,
            bg: self.bg,
            flags: self.flags,
            charsets: self.charsets,
        }
    }

    fn restore_cursor(&mut self, sc: SavedCursor) {
        self.cursor_row = sc.row.min(self.rows - 1);
        self.cursor_col = sc.col.min(self.cols - 1);
        self.fg = sc.fg;
        self.bg = sc.bg;
        self.flags = sc.flags;
        self.charsets = sc.charsets;
        self.wrap_pending = sc.wrap_pending && self.cursor_col + 1 == self.cols;
    }

    fn enter_alt_screen(&mut self, save_cursor: bool) {
        if self.alt_cells.is_some() {
            return;
        }
        self.alt_saved_cursor = save_cursor.then(|| self.save_cursor());
        let prev = std::mem::replace(&mut self.cells, vec![Row::blank(self.cols); self.rows]);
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
            if let Some(sc) = self.alt_saved_cursor.take() {
                if restore_cursor {
                    self.restore_cursor(sc);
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
    /// The line reached the right margin and continues at the start of the next row.
    /// `pad`: the last cell stays empty because a double-width character did not fit.
    fn soft_wrap(&mut self, pad: bool) {
        // At the bottom of the screen below a scroll region the cursor has no next row
        // to go to: the text carries on in the same row and nothing is joined later.
        let advances = self.cursor_row == self.scroll_bottom || self.cursor_row + 1 < self.rows;
        let row = &mut self.cells[self.cursor_row];
        row.wrapped = advances;
        row.wrap_pad = advances && pad;
        self.cursor_col = 0;
        self.linefeed();
    }

    /// Moves the cursor to the `n`th tab stop from here (every 8 columns).
    fn tab_forward(&mut self, n: usize) {
        self.wrap_pending = false;
        self.cursor_col = ((self.cursor_col / 8 + n) * 8).min(self.cols - 1);
    }

    fn tab_backward(&mut self, n: usize) {
        self.wrap_pending = false;
        self.cursor_col = (self.cursor_col.div_ceil(8).saturating_sub(n)) * 8;
    }

    /// Adds a combining mark to the character before the cursor.
    fn add_mark(&mut self, mark: char) {
        if !joins_previous(mark) {
            return;
        }
        let row = &self.cells[self.cursor_row];
        let Some(mut col) = (if self.wrap_pending {
            Some(self.cursor_col)
        } else {
            self.cursor_col.checked_sub(1)
        }) else {
            return;
        };
        if row[col].ch == WIDE_SPACER && col > 0 {
            col -= 1;
        }
        let before = row[col].ch;
        if before == WIDE_SPACER {
            return;
        }
        if let Some(ch) = self.clusters.with_mark(before, mark) {
            self.cells[self.cursor_row][col].ch = ch;
            if let Some((last, _)) = self.last_printed.as_mut().filter(|(c, _)| *c == before) {
                *last = ch;
            }
        }
    }

    /// Writes the cell content `c`, `width` columns wide, at the cursor and moves on.
    fn put_char(&mut self, c: char, mut width: usize) {
        self.last_printed = Some((c, width));
        if width == 2 && self.cols < 2 {
            width = 1;
        }
        if self.wrap_pending {
            self.wrap_pending = false;
            if self.auto_wrap {
                self.soft_wrap(false);
            }
        }
        // A wide character that does not fit in the last column wraps whole.
        if width == 2 && self.cursor_col + 1 >= self.cols {
            if self.auto_wrap {
                if self.cursor_row < self.rows && self.cursor_col < self.cols {
                    self.break_wide_pair_at(self.cursor_row, self.cursor_col);
                    self.cells[self.cursor_row][self.cursor_col].ch = ' ';
                }
                self.soft_wrap(true);
            } else {
                self.cursor_col = self.cols - 2;
            }
        }
        if self.cursor_row < self.rows && self.cursor_col < self.cols {
            if self.cursor_col + width >= self.cols {
                // The end of the row is written anew; whether the line goes on from here
                // is decided by the next character.
                self.cells[self.cursor_row].end_line();
            }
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
        let c = self.charsets.map(c);
        // Same widths as the shell and TUIs use (wcwidth): combining marks take
        // no cell, CJK and emoji take two.
        let width = unicode_width::UnicodeWidthChar::width(c).unwrap_or(1);
        if width == 0 {
            self.add_mark(c);
        } else if Clusters::is_placeholder(c) {
            // Printed by a program, it means itself.
            let ch = self.clusters.insert(c.encode_utf8(&mut [0; 4]), c);
            self.put_char(ch.unwrap_or(char::REPLACEMENT_CHARACTER), width);
        } else {
            self.put_char(c, width);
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
            0x09 => self.tab_forward(1),
            0x0a..=0x0c => self.linefeed(),
            0x0d => {
                self.wrap_pending = false;
                self.cursor_col = 0;
            }
            0x0e => self.charsets.shifted_out = true,
            0x0f => self.charsets.shifted_out = false,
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
            'I' => self.tab_forward(param_or(params, 0, 1)),
            'Z' => self.tab_backward(param_or(params, 0, 1)),
            'b' => {
                // REP: the character before once more. A screenful is all that can be seen.
                let n = param_or(params, 0, 1).min(self.cols * self.rows);
                if let Some((c, width)) = self.last_printed {
                    for _ in 0..n {
                        self.put_char(c, width);
                    }
                }
            }
            'J' => {
                let mode = param_raw(params, 0, 0);
                let blank = self.blank_cell();
                match mode {
                    0 => {
                        self.cells[self.cursor_row].erase(self.cursor_col..self.cols, blank);
                        for row in &mut self.cells[(self.cursor_row + 1)..] {
                            row.reset(self.cols, blank);
                        }
                    }
                    1 => {
                        for row in &mut self.cells[..self.cursor_row] {
                            row.reset(self.cols, blank);
                        }
                        self.cells[self.cursor_row].erase(0..self.cursor_col + 1, blank);
                    }
                    2 => {
                        for row in &mut self.cells {
                            row.reset(self.cols, blank);
                        }
                    }
                    // E3 erases saved lines only. The visible display has a
                    // separate command (ED 2) and the alternate screen no history.
                    3 if !self.is_alt_screen() => {
                        let dropped = self.scrollback.len();
                        self.scrollback.clear();
                        self.scroll_offset = 0;
                        self.lines_dropped(dropped);
                    }
                    _ => {}
                }
            }
            'K' => {
                let mode = param_raw(params, 0, 0);
                let blank = self.blank_cell();
                let row = &mut self.cells[self.cursor_row];
                // Erasing the end of the row ends the line there.
                match mode {
                    0 => row.erase(self.cursor_col..self.cols, blank),
                    1 => row.erase(0..self.cursor_col + 1, blank),
                    2 => row.reset(self.cols, blank),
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
                row.clear_split_glyph(self.cursor_col, blank);
                row.clear_split_glyph(self.cols - n, blank);
                row.copy_within(self.cursor_col..self.cols - n, self.cursor_col + n);
                row[self.cursor_col..self.cursor_col + n].fill(blank);
                row.end_line();
            }
            'P' => {
                let n = param_or(params, 0, 1).min(self.cols - self.cursor_col);
                let blank = self.blank_cell();
                let row = &mut self.cells[self.cursor_row];
                row.clear_split_glyph(self.cursor_col, blank);
                row.clear_split_glyph(self.cursor_col + n, blank);
                row.copy_within(self.cursor_col + n.., self.cursor_col);
                row[self.cols - n..].fill(blank);
                row.end_line();
            }
            'X' => {
                let n = param_or(params, 0, 1).min(self.cols - self.cursor_col);
                let blank = self.blank_cell();
                let row = &mut self.cells[self.cursor_row];
                row.erase(self.cursor_col..self.cursor_col + n, blank);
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
                self.saved_cursor = Some(self.save_cursor());
            }
            'u' => {
                if let Some(sc) = self.saved_cursor {
                    self.restore_cursor(sc);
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
        match intermediates {
            [] => {}
            b"(" => {
                self.charsets.line_drawing[0] = byte == b'0';
                return;
            }
            b")" => {
                self.charsets.line_drawing[1] = byte == b'0';
                return;
            }
            _ => return,
        }
        match byte {
            b'7' => {
                self.saved_cursor = Some(self.save_cursor());
            }
            b'8' => {
                if let Some(sc) = self.saved_cursor {
                    self.restore_cursor(sc);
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
                // The renderer compares cells with those of the last frame: a placeholder
                // must not mean something else now.
                let clusters = std::mem::take(&mut self.clusters);
                let (revision, bells) = (self.revision, self.bell_count);
                *self = TerminalGrid::new(c, r);
                self.max_scrollback = sb;
                self.clusters = clusters;
                self.revision = revision + 1;
                self.bell_count = bells;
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

    /// What `dialog` prints for a frame with TERM=xterm-256color.
    #[test]
    fn line_drawing_charset_draws_frames() {
        let mut grid = TerminalGrid::new(20, 5);
        feed(
            &mut grid,
            b"\x1b(0lqq\x1b(BTest\x1b(0qqk\x1b(B\r\n\x1b(0x\x1b(B x q\r\n",
        );
        assert_eq!(row_text(&grid, 0), "┌──Test──┐");
        assert_eq!(row_text(&grid, 1), "│ x q");

        // The older way: G1 is the line drawing set, SO and SI switch.
        feed(&mut grid, b"\x1b)0q\x0eq\x0fq");
        assert_eq!(row_text(&grid, 2), "q─q");

        // Save/restore cursor covers the set; a reset forgets it.
        feed(&mut grid, b"\r\n\x1b(0\x1b7\x1b(Bq\x1b8q");
        assert_eq!(row_text(&grid, 3), "─");
        feed(&mut grid, b"\x1bcq");
        assert_eq!(row_text(&grid, 0), "q");
    }

    #[test]
    fn repeats_the_last_character() {
        let mut grid = TerminalGrid::new(20, 4);
        feed(&mut grid, b"=\x1b[4b|\x1b[b\r\n\x1b(0q\x1b[3b\x1b(B");
        assert_eq!(row_text(&grid, 0), "=====||");
        assert_eq!(row_text(&grid, 1), "────");
        feed(&mut grid, "\r\n日\x1b[2b".as_bytes());
        assert_eq!(row_text(&grid, 2), "日\0日\0日\0");

        // Nothing printed yet, and a count without end.
        let mut grid = TerminalGrid::new(20, 4);
        feed(&mut grid, b"\x1b[5b");
        assert_eq!(row_text(&grid, 0), "");
        feed(&mut grid, b"x\x1b[65535b");
        assert!(grid.scrollback.len() <= 1);
    }

    #[test]
    fn moves_to_tab_stops_in_both_directions() {
        let mut grid = TerminalGrid::new(40, 4);
        let mut col = |seq: &[u8]| {
            feed(&mut grid, seq);
            grid.cursor_col
        };
        assert_eq!(col(b"\x1b[2I"), 16);
        assert_eq!(col(b"abc\x1b[Z"), 16);
        assert_eq!(col(b"\x1b[Z"), 8);
        assert_eq!(col(b"\x1b[9Z"), 0);
        assert_eq!(col(b"\x1b[99I"), 39);
    }

    #[test]
    fn restoring_the_cursor_at_the_margin_keeps_the_last_character() {
        for commands in [
            "\x1b7\r\x1b8",
            "\x1b[s\r\x1b[u",
            "\x1b[?1049hother\x1b[?1049l",
        ] {
            let mut grid = TerminalGrid::new(10, 3);
            feed(&mut grid, format!("1234567890{commands}X").as_bytes());
            assert_eq!(row_text(&grid, 0), "1234567890");
            assert_eq!(grid.cells[1][0].ch, 'X');
        }
        // While a full-screen application is open the primary screen reflows.
        let mut grid = TerminalGrid::new(10, 3);
        feed(&mut grid, b"1234567890\x1b[?1049hother");
        grid.resize(20, 3);
        feed(&mut grid, b"\x1b[?1049lX");
        assert_eq!(row_text(&grid, 0).trim_end(), "1234567890X");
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
        feed(&mut grid, "a日b\u{200b}c".as_bytes());
        assert_eq!(grid.cells[0][0].ch, 'a');
        assert_eq!(grid.cells[0][1].ch, '日');
        assert_eq!(grid.cells[0][2].ch, WIDE_SPACER);
        assert_eq!(grid.cells[0][3].ch, 'b');
        // a zero-width space takes no cell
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
    fn selecting_either_half_keeps_the_whole_wide_glyph() {
        let mut grid = TerminalGrid::new(10, 3);
        feed(&mut grid, "a日b".as_bytes());
        let at = |col| GridPos { row: 0, col };
        for (start, end, text) in [(2, 3, "日b"), (3, 2, "日b"), (0, 1, "a日"), (2, 2, "日")] {
            grid.selection = Some((at(start), at(end)));
            assert_eq!(grid.extract_selected_text().as_deref(), Some(text));
            assert!(grid.is_selected(0, 1) && grid.is_selected(0, 2));
        }
    }

    #[test]
    fn editing_a_row_never_leaves_half_a_wide_glyph() {
        for edit in [
            "3G\x1b[K",
            "2G\x1b[1K",
            "3G\x1b[J",
            "2G\x1b[1J",
            "2G\x1b[X",
            "3G\x1b[X",
            "2G\x1b[P",
            "3G\x1b[P",
            "3G\x1b[@",
        ] {
            let mut grid = TerminalGrid::new(10, 3);
            feed(&mut grid, format!("a日b\x1b[{edit}").as_bytes());
            assert!(
                grid.cells[0]
                    .iter()
                    .all(|c| !matches!(c.ch, '日' | WIDE_SPACER)),
                "{edit:?}"
            );
        }
        let mut grid = TerminalGrid::new(10, 3);
        feed(&mut grid, "12345678日\r\x1b[@".as_bytes());
        assert_eq!(grid.cells[0][9].ch, ' ');
        feed(&mut grid, b"\r\x1b[2P");
        assert_eq!(row_text(&grid, 0).trim_end(), "2345678");
        grid.resize(11, 3);
        feed(&mut grid, "\x1b[?1049h123456789日".as_bytes());
        grid.resize(10, 3);
        assert_eq!(grid.cells[0][9].ch, ' ');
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
            "\u{308}".as_bytes(),
            "\u{100001}".as_bytes(),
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
            b"b",
            b"I",
            b"Z",
            b"\x1b(0",
            b"\x0e",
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
            assert!(grid.scrollback.iter().all(|r| r.len() == grid.cols));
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

    /// Scrollback and screen as rows of text.
    fn all_rows(grid: &TerminalGrid) -> Vec<String> {
        grid.scrollback
            .iter()
            .chain(&grid.cells)
            .map(|row| {
                let text: String = row.iter().map(|c| c.ch).collect();
                text.trim_end().to_string()
            })
            .collect()
    }

    /// Scrollback and screen as the lines the program wrote: soft-wrapped rows joined,
    /// without the unused rows at the end.
    fn logical_lines(grid: &TerminalGrid) -> Vec<String> {
        let mut lines = Vec::new();
        let mut line = String::new();
        for row in grid.scrollback.iter().chain(&grid.cells) {
            let cells = if row.wrap_pad {
                &row[..row.len() - 1]
            } else {
                &row[..]
            };
            line.extend(cells.iter().map(|c| c.ch).filter(|&ch| ch != WIDE_SPACER));
            if !row.wrapped {
                lines.push(line.trim_end().to_string());
                line.clear();
            }
        }
        lines.push(line.trim_end().to_string());
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }

    fn cursor_char(grid: &TerminalGrid) -> char {
        grid.cells[grid.cursor_row][grid.cursor_col].ch
    }

    #[test]
    fn resize_rewraps_soft_wrapped_lines_and_back() {
        let mut grid = TerminalGrid::new(20, 6);
        let long = "The quick brown fox jumps over the lazy dog again.";
        feed(&mut grid, format!("{long}\r\nshort\r\n$ ").as_bytes());
        let original = (grid.scrollback.clone(), grid.cells.clone());
        assert_eq!(
            all_rows(&grid)[..5],
            [
                "The quick brown fox",
                "jumps over the lazy",
                "dog again.",
                "short",
                "$"
            ]
        );
        assert_eq!((grid.cursor_row, grid.cursor_col), (4, 2));

        // Narrower: nothing is cut off, the line takes more rows. They fill the unused
        // row at the bottom first, then the first row moves into the scrollback.
        grid.resize(10, 6);
        assert_eq!(
            all_rows(&grid),
            [
                "The quick",
                "brown fox",
                "jumps over",
                " the lazy",
                "dog again.",
                "short",
                "$"
            ]
        );
        assert_eq!(grid.scrollback.len(), 1);
        assert_eq!((grid.cursor_row, grid.cursor_col), (5, 2));
        assert_eq!(logical_lines(&grid), [long, "short", "$"]);

        // Back: exactly the rows from before, scrollback empty again.
        grid.resize(20, 6);
        assert_eq!((&grid.scrollback, &grid.cells), (&original.0, &original.1));
        assert_eq!((grid.cursor_row, grid.cursor_col), (4, 2));

        // Wide enough for the whole line: one row.
        grid.resize(60, 6);
        assert_eq!(all_rows(&grid)[..3], [long, "short", "$"]);
        assert_eq!((grid.cursor_row, grid.cursor_col), (2, 2));
        assert!(grid.cells.iter().all(|r| !r.wrapped));
        grid.resize(20, 6);
        assert_eq!((&grid.scrollback, &grid.cells), (&original.0, &original.1));
    }

    #[test]
    fn resize_adds_no_blank_lines_after_coloured_output() {
        for colour in ["", "\x1b[32m", "\x1b[1;38;2;1;2;3m"] {
            let mut grid = TerminalGrid::new(80, 5);
            for i in 0..12 {
                // The colour stays on while the lines scroll.
                feed(&mut grid, format!("{colour}line {i}\x1b[K\r\n").as_bytes());
            }
            assert_eq!(grid.scrollback.len(), 8);
            let before = logical_lines(&grid);
            grid.resize(40, 5);
            assert_eq!(grid.scrollback.len(), 8, "{colour:?}");
            assert_eq!(logical_lines(&grid), before);
        }
        // A background colour is visible and stays.
        let mut grid = TerminalGrid::new(80, 5);
        feed(&mut grid, b"\x1b[41m\x1b[K");
        assert_eq!(grid.cells[0][79].bg, TermColor::Indexed(1));
    }

    #[test]
    fn resize_does_not_join_lines_the_program_ended() {
        let mut grid = TerminalGrid::new(10, 5);
        // The first line fills the row exactly and ends with a line break.
        feed(&mut grid, b"0123456789\r\nabc\r\n\r\nxyz");
        assert!(grid.cells.iter().all(|r| !r.wrapped));
        grid.resize(30, 5);
        assert_eq!(all_rows(&grid), ["0123456789", "abc", "", "xyz", ""]);
        grid.resize(12, 5);
        assert_eq!(all_rows(&grid), ["0123456789", "abc", "", "xyz", ""]);

        // Erasing the end of a wrapped row ends the line there.
        let mut grid = TerminalGrid::new(10, 5);
        feed(&mut grid, b"0123456789abc\x1b[1;6H\x1b[K");
        assert_eq!(all_rows(&grid)[..2], ["01234", "abc"]);
        grid.resize(30, 5);
        assert_eq!(all_rows(&grid)[..2], ["01234", "abc"]);
    }

    #[test]
    fn resize_keeps_the_cursor_on_its_character() {
        // At the end of a wrapped line: typing goes on where it stopped.
        let mut grid = TerminalGrid::new(20, 6);
        feed(&mut grid, b"$ echo one two three four five six");
        grid.resize(12, 6);
        assert_eq!(
            all_rows(&grid)[..3],
            ["$ echo one t", "wo three fou", "r five six"]
        );
        assert_eq!((grid.cursor_row, grid.cursor_col), (2, 10));
        feed(&mut grid, b"!");
        grid.resize(40, 6);
        assert_eq!(all_rows(&grid)[0], "$ echo one two three four five six!");
        assert_eq!((grid.cursor_row, grid.cursor_col), (0, 35));

        // In the middle of a line, on the 'X'.
        let mut grid = TerminalGrid::new(20, 6);
        feed(
            &mut grid,
            b"first\r\n0123456789abcdefghijKLMNOPQRSTUVWXYZ\x1b[3;14H",
        );
        assert_eq!(cursor_char(&grid), 'X');
        for cols in [13, 10, 37, 11, 80, 20] {
            grid.resize(cols, 6);
            assert_eq!(cursor_char(&grid), 'X', "{cols} columns");
        }
        assert_eq!((grid.cursor_row, grid.cursor_col), (2, 13));

        // Behind the text, in cells nothing was written to (a prompt after `clear`).
        let mut grid = TerminalGrid::new(20, 6);
        feed(&mut grid, b"ab\x1b[1;16H");
        grid.resize(10, 6);
        assert_eq!((grid.cursor_row, grid.cursor_col), (1, 5));
        feed(&mut grid, b"c");
        grid.resize(20, 6);
        assert_eq!(all_rows(&grid)[0], "ab             c");
        assert_eq!((grid.cursor_row, grid.cursor_col), (0, 16));
    }

    #[test]
    fn resize_keeps_a_pending_wrap() {
        // The row is full, the cursor waits at the margin: the next character must
        // neither overwrite the last one nor leave a gap.
        for cols in [10, 15, 5 + 10, 40] {
            let mut grid = TerminalGrid::new(15, 4);
            feed(&mut grid, b"0123456789abcde");
            assert_eq!((grid.cursor_row, grid.cursor_col), (0, 14));
            grid.resize(cols, 4);
            feed(&mut grid, b"XY");
            assert_eq!(
                logical_lines(&grid),
                ["0123456789abcdeXY"],
                "{cols} columns"
            );
        }
        // Shrunk to a width the text fills exactly.
        let mut grid = TerminalGrid::new(30, 4);
        feed(&mut grid, b"0123456789abcdefghij");
        grid.resize(10, 4);
        assert_eq!((grid.cursor_row, grid.cursor_col), (1, 9));
        feed(&mut grid, b"Z");
        assert_eq!(all_rows(&grid)[..3], ["0123456789", "abcdefghij", "Z"]);
    }

    #[test]
    fn resize_never_splits_a_wide_character() {
        let text = "abcdefghi日本語xyz";
        let mut grid = TerminalGrid::new(12, 5);
        feed(&mut grid, text.as_bytes());
        // 本 does not fit in the last column: padding, then the next row.
        assert!(grid.cells[0].wrapped && grid.cells[0].wrap_pad);
        assert_eq!(grid.cells[0][11].ch, ' ');
        assert_eq!(grid.cells[1][0].ch, '本');
        let original = grid.cells.clone();

        for cols in [10, 11, 13, 14, 16, 12] {
            grid.resize(cols, 5);
            assert_eq!(logical_lines(&grid), [text], "{cols} columns");
            for row in &grid.cells {
                assert_ne!(row[0].ch, WIDE_SPACER, "{cols} columns: right half alone");
                for (col, cell) in row.iter().enumerate() {
                    if unicode_width::UnicodeWidthChar::width(cell.ch) == Some(2) {
                        assert_eq!(
                            row.get(col + 1).map(|c| c.ch),
                            Some(WIDE_SPACER),
                            "{cols} columns: left half alone"
                        );
                    }
                }
            }
        }
        assert_eq!(grid.cells, original);
        // 10 columns: 日 would straddle the margin.
        grid.resize(10, 5);
        assert_eq!(all_rows(&grid)[..2], ["abcdefghi", "日\0本\0語\0xyz"]);
        assert!(grid.cells[0].wrap_pad);
        // One row: the padding is gone again.
        grid.resize(40, 5);
        assert_eq!(all_rows(&grid)[0], "abcdefghi日\0本\0語\0xyz");

        // The cursor on a wide character stays on it.
        let mut grid = TerminalGrid::new(12, 5);
        feed(&mut grid, text.as_bytes());
        feed(&mut grid, b"\x1b[2;1H");
        assert_eq!(cursor_char(&grid), '本');
        grid.resize(11, 5);
        assert_eq!(cursor_char(&grid), '本');
        grid.resize(30, 5);
        assert_eq!(cursor_char(&grid), '本');
    }

    #[test]
    fn resize_rewraps_the_scrollback() {
        let mut grid = TerminalGrid::new(20, 6);
        grid.set_max_scrollback(500);
        let mut expected = Vec::new();
        for i in 0..30 {
            // 30 characters: two rows at 20 columns.
            let line = format!("line {i:02} {}", "abcdefghijklmnopqrstuv");
            feed(&mut grid, format!("{line}\r\n").as_bytes());
            expected.push(line);
        }
        feed(&mut grid, b"$ ");
        expected.push("$".to_string());
        assert_eq!(grid.scrollback.len(), 55);
        assert_eq!(logical_lines(&grid), expected);
        let original = (grid.scrollback.clone(), grid.cells.clone());

        // Three rows each: the screen keeps the cursor row, the rest is scrollback.
        grid.resize(10, 6);
        assert_eq!(grid.scrollback.len(), 85);
        assert_eq!(logical_lines(&grid), expected);
        assert_eq!((grid.cursor_row, grid.cursor_col), (5, 2));
        assert_eq!(all_rows(&grid)[0], "line 00 ab");
        assert!(grid.scrollback[0].wrapped && grid.scrollback[1].wrapped);
        assert!(!grid.scrollback[2].wrapped);

        // One row each: the scrollback gives rows back to the screen.
        grid.resize(40, 6);
        assert_eq!(grid.scrollback.len(), 25);
        assert_eq!(all_rows(&grid)[..30], expected[..30]);
        assert_eq!((grid.cursor_row, grid.cursor_col), (5, 2));
        assert_eq!(row_text(&grid, 4), expected[29]);

        grid.resize(20, 6);
        assert_eq!((&grid.scrollback, &grid.cells), (&original.0, &original.1));

        // A view scrolled back stays on its line.
        grid.scroll_view(21);
        let top: String = grid.visible_row(0).unwrap().iter().map(|c| c.ch).collect();
        assert_eq!(top.trim_end(), "line 17 abcdefghijkl");
        grid.resize(40, 6);
        let top: String = grid.visible_row(0).unwrap().iter().map(|c| c.ch).collect();
        assert_eq!(top.trim_end(), expected[17]);
        grid.resize(10, 6);
        let top: String = grid.visible_row(0).unwrap().iter().map(|c| c.ch).collect();
        assert_eq!(top.trim_end(), "line 17 ab");

        // More rows than the scrollback may hold: the oldest go, nothing else changes.
        let mut grid = TerminalGrid::new(40, 6);
        grid.set_max_scrollback(500);
        for i in 0..400 {
            feed(
                &mut grid,
                format!("{i:03} {}\r\n", "x".repeat(30)).as_bytes(),
            );
        }
        grid.resize(10, 6);
        assert_eq!(grid.scrollback.len(), 500);
        let lines = logical_lines(&grid);
        assert_eq!(lines.last().unwrap(), &format!("399 {}", "x".repeat(30)));
        assert!(lines.len() > 120);
    }

    #[test]
    fn resize_leaves_the_alternate_screen_unwrapped() {
        let mut grid = TerminalGrid::new(20, 5);
        let long = "primary line that is longer than twenty columns";
        feed(&mut grid, format!("{long}\r\n$ ").as_bytes());
        feed(&mut grid, b"\x1b[?1049h");
        feed(
            &mut grid,
            b"alternate screen text beyond the margin\x1b[4;1Hstatus",
        );
        assert_eq!(row_text(&grid, 0), "alternate screen tex");
        assert_eq!(row_text(&grid, 1), "t beyond the margin");

        grid.resize(12, 5);
        assert!(grid.is_alt_screen());
        // Cut, not re-wrapped, and nothing of it went to the scrollback.
        assert_eq!(row_text(&grid, 0), "alternate sc");
        assert_eq!(row_text(&grid, 1), "t beyond the");
        assert_eq!(row_text(&grid, 3), "status");
        assert!(grid.scrollback.is_empty());
        assert_eq!(grid.cells.len(), 5);
        assert!(grid.cells.iter().all(|r| r.len() == 12 && !r.wrapped));
        assert_eq!((grid.cursor_row, grid.cursor_col), (3, 6));

        grid.resize(30, 5);
        assert_eq!(row_text(&grid, 0), "alternate sc");

        // The primary screen behind it followed both changes.
        feed(&mut grid, b"\x1b[?1049l");
        assert_eq!(
            all_rows(&grid)[..3],
            ["primary line that is longer th", "an twenty columns", "$"]
        );
        assert_eq!((grid.cursor_row, grid.cursor_col), (2, 2));

        // Leaving at another width than entering.
        feed(&mut grid, b"\x1b[?1049h");
        grid.resize(60, 5);
        feed(&mut grid, b"\x1b[?1049l");
        assert_eq!(all_rows(&grid)[..2], [long, "$"]);
        assert_eq!((grid.cursor_row, grid.cursor_col), (1, 2));
        feed(&mut grid, b"ls");
        assert_eq!(row_text(&grid, 1), "$ ls");
    }

    /// Whatever the widths and heights, what the program wrote stays what it wrote.
    #[test]
    fn resize_sequences_keep_every_line() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let alphabet: Vec<char> = "abcdefghij klmnop 日本語😀é0123456789".chars().collect();
        for round in 0..40 {
            let (cols, rows) = (10 + next(50) as usize, 3 + next(12) as usize);
            let mut grid = TerminalGrid::new(cols, rows);
            let mut expected = Vec::new();
            for _ in 0..next(60) {
                let line: String = (0..next(90))
                    .map(|_| alphabet[next(alphabet.len() as u64) as usize])
                    .collect();
                feed(&mut grid, format!("{line}\r\n").as_bytes());
                expected.push(line.trim_end().to_string());
            }
            feed(&mut grid, b"$ ls");
            expected.push("$ ls".to_string());
            assert_eq!(logical_lines(&grid), expected, "round {round}: before");

            for step in 0..12 {
                let (cols, rows) = (10 + next(90) as usize, 2 + next(20) as usize);
                grid.resize(cols, rows);
                assert_eq!(
                    logical_lines(&grid),
                    expected,
                    "round {round} step {step}: {cols}x{rows}"
                );
                assert_eq!(grid.cells.len(), rows);
                assert!(grid
                    .scrollback
                    .iter()
                    .chain(&grid.cells)
                    .all(|r| r.len() == cols));
                // The cursor is still behind "$ ls".
                let col = grid.cursor_col + usize::from(grid.wrap_pending);
                assert!(col >= 1, "round {round} step {step}");
                assert_eq!(grid.cells[grid.cursor_row][col - 1].ch, 's');
            }
        }
    }

    /// Timing of a reflow; run with
    /// `cargo test -p vexel-term --release -- --ignored --nocapture reflow_timing`.
    #[test]
    #[ignore]
    fn reflow_timing() {
        for (scrollback, long_every) in [(5_000, 10), (50_000, 10), (50_000, 1)] {
            let mut grid = TerminalGrid::new(200, 50);
            grid.set_max_scrollback(scrollback);
            let mut data = Vec::new();
            for i in 0..scrollback {
                let len = if i % long_every == 0 { 190 } else { 40 };
                data.extend(std::iter::repeat_n(b'x', len));
                data.extend(b"\r\n");
            }
            feed(&mut grid, &data);
            for cols in [199, 120, 121, 200] {
                let t = std::time::Instant::now();
                grid.resize(cols, 50);
                println!(
                    "{scrollback} lines, every {long_every}. long -> {cols} columns: {:?} ({} rows)",
                    t.elapsed(),
                    grid.scrollback.len()
                );
            }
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
    fn selection_copies_a_wrapped_line_as_one_line() {
        let mut grid = TerminalGrid::new(10, 5);
        feed(
            &mut grid,
            "echo one two three\r\nabcdefghi日本\r\nend".as_bytes(),
        );
        assert_eq!(
            all_rows(&grid)[..5],
            ["echo one t", "wo three", "abcdefghi", "日\0本\0", "end"]
        );
        grid.selection = Some((GridPos { row: 0, col: 0 }, GridPos { row: 4, col: 9 }));
        assert_eq!(
            grid.extract_selected_text().as_deref(),
            Some("echo one two three\nabcdefghi日本\nend")
        );
        // Ending in the first row of a wrapped line: nothing of the next row, no break.
        grid.selection = Some((GridPos { row: 0, col: 5 }, GridPos { row: 0, col: 9 }));
        assert_eq!(grid.extract_selected_text().as_deref(), Some("one t"));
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
    fn clearing_history_keeps_the_screen_and_its_selection() {
        let mut grid = TerminalGrid::new(10, 2);
        feed(&mut grid, b"a\r\nb\r\nc");
        let visible = grid.stable_line(1);
        let (a, b) = (GridPos { row: 1, col: 0 }, GridPos { row: 2, col: 0 });
        grid.selection = Some((a, b));
        grid.scroll_view(1);
        feed(&mut grid, b"\x1b[3J");
        assert!(grid.scrollback.is_empty());
        assert_eq!(grid.scroll_offset, 0);
        assert_eq!(grid.stable_line(0), visible);
        assert_eq!(grid.extract_selected_text().as_deref(), Some("b\nc"));
        feed(&mut grid, b"\r\nd\x1b[?1049hTUI\x1b[3J");
        assert_eq!(grid.scrollback.len(), 1);
        assert_eq!(row_text(&grid, 0).trim_end(), "TUI");
        feed(&mut grid, b"\x1b[?1049l\x1b[2J\x1b[3J");
        assert!(grid.scrollback.is_empty());
        assert!(grid.cells.iter().all(Row::is_blank));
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

    /// The text a match covers.
    fn match_text(grid: &TerminalGrid, m: SearchMatch) -> String {
        (m.abs_line..=m.end_line)
            .flat_map(|line| {
                let cols = m.cols_in(line).unwrap();
                row_chars(grid.row_at_abs(line).unwrap())
                    .filter(move |(col, _)| cols.contains(col))
                    .map(|(_, ch)| ch)
            })
            .collect()
    }

    #[test]
    fn search_knows_umlauts_wide_characters_and_wrapped_lines() {
        let mut grid = TerminalGrid::new(20, 4);
        feed(
            &mut grid,
            "Übung macht\r\nein 日本語 Text\r\n0123456789 the quick brown fox\r\nend".as_bytes(),
        );
        let found = |grid: &TerminalGrid, q: &str| -> Vec<String> {
            let matches = grid.search(q);
            matches.iter().map(|&m| match_text(grid, m)).collect()
        };
        assert_eq!(found(&grid, "übung"), ["Übung"]);
        assert_eq!(found(&grid, "ÜBUNG"), ["Übung"]);
        assert_eq!(found(&grid, "日本"), ["日本"]);
        assert_eq!(found(&grid, "語 t"), ["語 T"]);
        // Across the margin, also when it has scrolled away.
        assert!(grid.cells.iter().any(|r| r.wrapped));
        assert_eq!(found(&grid, "quick brown"), ["quick brown"]);
        let m = grid.search("quick brown")[0];
        assert_eq!(m.end_line, m.abs_line + 1);
        feed(&mut grid, b"\r\na\r\nb\r\nc\r\nd");
        assert_eq!(found(&grid, "quick brown"), ["quick brown"]);
        // A wide character that did not fit leaves no gap; its right half belongs to it.
        let mut grid = TerminalGrid::new(12, 4);
        feed(&mut grid, "abcdefghi日本語".as_bytes());
        assert!(grid.cells[0].wrap_pad);
        assert_eq!(found(&grid, "日本"), ["日本"]);
        assert_eq!(grid.search("語")[0].col_end, 4);
        // Lines the program ended stay apart.
        let mut grid = TerminalGrid::new(10, 4);
        feed(&mut grid, b"0123456789\r\nabc");
        assert!(grid.search("9a").is_empty());
    }

    #[test]
    fn combining_marks_stay_on_their_letter() {
        let glyphs = |grid: &TerminalGrid, row: usize| -> String {
            let text: String = grid.cells[row].iter().map(|c| grid.glyph(c.ch)).collect();
            text.trim_end().to_string()
        };
        let select_row = |grid: &mut TerminalGrid, row: usize| {
            let end = grid.cols - 1;
            grid.selection = Some((GridPos { row, col: 0 }, GridPos { row, col: end }));
            grid.extract_selected_text().unwrap()
        };
        // A file name from a Mac: looks like "Müller", and the copy still names the file.
        let mac = "Mu\u{308}ller.txt";
        let mut grid = TerminalGrid::new(20, 5);
        feed(&mut grid, mac.as_bytes());
        assert_eq!(glyphs(&grid, 0), "Müller.txt");
        assert_eq!(grid.cursor_col, 10);
        assert_eq!(select_row(&mut grid, 0), mac);
        // Found in either spelling, and so is a "ü" typed as one character.
        feed(&mut grid, "\r\nMÜLLER".as_bytes());
        assert_eq!(grid.search("müller").len(), 2);
        assert_eq!(grid.search("mu\u{308}ller").len(), 2);

        // Two marks, one without a single character, on wide characters, and at the margin.
        let marks = "a\u{323}\u{302}x\u{301}か\u{3099}❤\u{fe0f}!";
        feed(&mut grid, format!("\r\n{marks}").as_bytes());
        assert_eq!(glyphs(&grid, 2).replace('\0', ""), "ậxが❤!");
        assert_eq!(select_row(&mut grid, 2), marks);
        feed(&mut grid, "\x1b[4;20Hu\u{308}v".as_bytes());
        assert_eq!(grid.glyph(grid.cells[3][19].ch), 'ü');
        assert_eq!(grid.cells[4][0].ch, 'v');

        // Nothing before it on the row; repeated by REP; endless marks.
        let mut grid = TerminalGrid::new(20, 5);
        feed(&mut grid, "\u{308}u\u{308}\x1b[2b".as_bytes());
        assert_eq!(glyphs(&grid, 0), "üüü");
        feed(
            &mut grid,
            format!("\r\nx{}", "\u{301}".repeat(5000)).as_bytes(),
        );
        assert!(select_row(&mut grid, 1).len() <= Clusters::MAX_TEXT);
        // A reset does not change what the placeholders mean.
        let before = grid.cells[0][0].ch;
        feed(&mut grid, "\x1bce\u{301}".as_bytes());
        assert_ne!(grid.cells[0][0].ch, before);
        assert_eq!(glyphs(&grid, 0), "é");
    }

    #[test]
    fn private_characters_print_as_themselves() {
        let mut grid = TerminalGrid::new(20, 4);
        // The first is taken as a placeholder before a program prints that character.
        feed(&mut grid, "u\u{308}\u{100000}\u{100001}".as_bytes());
        let text: Vec<char> = (0..3).map(|c| grid.glyph(grid.cells[0][c].ch)).collect();
        assert_eq!(text, ['ü', '\u{100000}', '\u{100001}']);
    }

    /// The cursor is above a long line, and a smaller window has no room for all of it.
    #[test]
    fn a_line_cut_off_by_a_smaller_window_is_still_found() {
        for (cols, rows) in [(20, 3), (19, 3)] {
            let mut grid = TerminalGrid::new(20, 5);
            feed(
                &mut grid,
                b"a\r\nb\r\nsee https://example.org/long/path\x1b[H",
            );
            grid.resize(cols, rows);
            assert_eq!(grid.search("example").len(), 1, "{cols}x{rows}");
            assert!(grid.extract_url_at(2, 6).is_some());
            // What is printed there next is a line of its own.
            feed(&mut grid, b"\x1b[3;1H\r\nnext");
            assert!(grid.search("next").iter().all(|m| m.col_start == 0));
            assert!(!grid.cells[1].wrapped, "{cols}x{rows}");
        }
    }

    #[test]
    fn a_wrapped_url_opens_whole() {
        let url = "https://example.org/a/long/path?with=a&query=that&goes=on";
        let mut grid = TerminalGrid::new(20, 8);
        feed(&mut grid, format!("see {url}, or\r\nnext").as_bytes());
        for (row, col) in [(0, 4), (0, 19), (1, 0), (1, 10), (3, 0)] {
            assert_eq!(
                grid.extract_url_at(row, col).as_deref(),
                Some(url),
                "{row}/{col}"
            );
        }
        assert_eq!(grid.extract_url_at(0, 1), None);
        assert_eq!(grid.extract_url_at(4, 1), None);
        assert_eq!(grid.extract_url_at(7, 19), None);
        // From the scrollback into the screen.
        feed(&mut grid, b"\r\n1\r\n2\r\n3\r\n4\r\n5");
        assert!(!grid.scrollback.is_empty());
        assert_eq!(grid.extract_url_at(0, 0).as_deref(), Some(url));
        // Not beyond a line the program ended.
        let mut grid = TerminalGrid::new(19, 4);
        feed(&mut grid, b"https://example.org\r\nnext");
        assert_eq!(
            grid.extract_url_at(0, 3).as_deref(),
            Some("https://example.org")
        );
    }

    /// Time to search a full scrollback; run with
    /// `cargo test -p vexel-term --release -- --ignored --nocapture search_timing`.
    #[test]
    #[ignore]
    fn search_timing() {
        let mut grid = TerminalGrid::new(160, 50);
        grid.set_max_scrollback(50_000);
        for i in 0..50_000 {
            feed(
                &mut grid,
                format!("{i} {}\r\n", "lorem ipsum ".repeat(8)).as_bytes(),
            );
        }
        for q in ["ipsum", "nowhere", "übung"] {
            let t = std::time::Instant::now();
            let n = grid.search(q).len();
            println!("{q}: {n} matches in {:?}", t.elapsed());
        }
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
