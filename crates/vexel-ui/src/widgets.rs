use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use vexel_protocol::ipc::{
    default_socket_path, IpcMethod, IpcRequest, IpcResponse, LocaleStateInfo,
};
use vexel_protocol::theme::Theme;

use crate::canvas::Canvas;
use crate::color::Color;
use crate::text::{TextAlign, TextEngine, TextStyle};

/// Simple floating-point rectangle returned by widget renderers for hit-testing.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UiRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl UiRect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        self.w > 0.0
            && self.h > 0.0
            && px >= self.x
            && px <= self.x + self.w
            && py >= self.y
            && py <= self.y + self.h
    }
}

/// Platform-agnostic key events accepted by [`TextInput::handle_key`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKey {
    Left,
    Right,
    Home,
    End,
    BackSpace,
    Delete,
    Return,
    Escape,
    Tab,
    Char(char),
    Other,
}

impl InputKey {
    /// The key for an XKB keysym (`Keysym::raw()`) and the text it typed, if any. The keypad's
    /// arrows, Home, End, Delete and Enter count like the main ones.
    pub fn from_keysym(keysym: u32, utf8: Option<&str>) -> Self {
        match keysym {
            0xff51 | 0xff96 => Self::Left,
            0xff53 | 0xff98 => Self::Right,
            0xff50 | 0xff95 => Self::Home,
            0xff57 | 0xff9c => Self::End,
            0xff08 => Self::BackSpace,
            0xffff | 0xff9f => Self::Delete,
            0xff0d | 0xff8d => Self::Return,
            0xff1b => Self::Escape,
            0xff09 | 0xfe20 => Self::Tab,
            _ => match utf8.and_then(|s| s.chars().next()) {
                Some(ch) if !ch.is_control() => Self::Char(ch),
                // With Ctrl held the text is a control character; the keysym says the letter.
                _ => match u8::try_from(keysym) {
                    Ok(raw @ 0x20..=0x7e) => Self::Char(raw as char),
                    _ => Self::Other,
                },
            },
        }
    }

    /// Whether a text field should repeat this key while it is held: typing, deleting and
    /// moving by a character or word. Not Enter or Escape (holding them would answer the next
    /// dialog as well) and not the clipboard keys.
    pub fn repeats_in_text(self, ctrl: bool, alt: bool) -> bool {
        match self {
            Self::Left | Self::Right | Self::BackSpace | Self::Delete => true,
            Self::Char(ch) => !alt && (!ctrl || ch.eq_ignore_ascii_case(&'w')),
            _ => false,
        }
    }
}

/// Result of feeding a key event into [`TextInput::handle_key`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextInputEvent {
    /// Text content changed.
    Changed,
    /// Caret or selection changed without modifying text.
    Moved,
    /// User pressed Enter / Return.
    Submitted,
    /// User pressed Escape.
    Cancelled,
    /// Key was not handled by the input.
    Ignored,
}

/// Hit-test areas produced when rendering a [`TextInput`].
#[derive(Debug, Clone, Copy, Default)]
pub struct TextInputDrawResult {
    /// Full bounding box of the input field.
    pub box_rect: UiRect,
    /// Optional right-side action button (eye toggle for password mode, `×` clear button for non-empty plain mode).
    pub action_rect: Option<UiRect>,
}

/// Reusable single-line text / password input with full cursor, selection, word-jump,
/// clipboard (`Ctrl+C`/`X`/`V`), horizontal scroll-to-caret, and password reveal toggle.
#[derive(Clone)]
pub struct TextInput {
    text: String,
    /// Byte offset of caret (always on a valid UTF-8 char boundary).
    cursor: usize,
    /// Optional selection anchor (byte offset). When `Some(a)` and `a != cursor`, `[min..max]` is selected.
    anchor: Option<usize>,
    /// Horizontal pixel scroll offset for long inputs.
    scroll_x: f32,
    /// Mask text with bullets (`•`) unless `revealed` is true.
    pub masked: bool,
    /// Reveal password text when `masked` is true.
    pub revealed: bool,
    /// Whether this input currently holds keyboard focus.
    pub focused: bool,
    /// Last edit/navigation timestamp to keep caret solid while actively typing.
    blink_epoch: Instant,
}

impl std::fmt::Debug for TextInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = if self.masked {
            "<redacted>"
        } else {
            self.text()
        };
        f.debug_struct("TextInput")
            .field("text", &text)
            .field("cursor", &self.cursor)
            .field("anchor", &self.anchor)
            .field("masked", &self.masked)
            .field("revealed", &self.revealed)
            .field("focused", &self.focused)
            .finish_non_exhaustive()
    }
}

impl Default for TextInput {
    fn default() -> Self {
        Self::new()
    }
}

fn zeroize_string_bytes(s: &mut String) {
    // SAFETY: writing 0x00 bytes into a UTF-8 String buffer keeps valid UTF-8 (NUL is valid UTF-8),
    // and we immediately clear the length afterward.
    unsafe {
        for b in s.as_bytes_mut() {
            std::ptr::write_volatile(b, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    s.clear();
}

impl Drop for TextInput {
    fn drop(&mut self) {
        if self.masked && !self.text.is_empty() {
            zeroize_string_bytes(&mut self.text);
        }
    }
}

impl TextInput {
    pub fn new() -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            anchor: None,
            scroll_x: 0.0,
            masked: false,
            revealed: false,
            focused: true,
            blink_epoch: Instant::now(),
        }
    }

    pub fn new_password() -> Self {
        let mut input = Self::new();
        input.masked = true;
        input
    }

    pub fn with_text(text: impl Into<String>) -> Self {
        let s = text.into();
        let len = s.len();
        Self {
            text: s,
            cursor: len,
            anchor: None,
            scroll_x: 0.0,
            masked: false,
            revealed: false,
            focused: true,
            blink_epoch: Instant::now(),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        if self.masked {
            zeroize_string_bytes(&mut self.text);
            self.revealed = false;
        }
        self.text = text.into();
        self.cursor = self.text.len();
        self.anchor = None;
        self.scroll_x = 0.0;
        self.touch();
    }

    pub fn clear(&mut self) {
        if self.masked {
            zeroize_string_bytes(&mut self.text);
            self.revealed = false;
        } else {
            self.text.clear();
        }
        self.cursor = 0;
        self.anchor = None;
        self.scroll_x = 0.0;
        self.touch();
    }

    pub fn touch(&mut self) {
        self.blink_epoch = Instant::now();
    }

    pub fn toggle_reveal(&mut self) {
        if self.masked {
            self.revealed = !self.revealed;
            self.touch();
        }
    }

    pub fn select_all(&mut self) {
        if self.text.is_empty() {
            self.anchor = None;
            self.cursor = 0;
        } else {
            self.anchor = Some(0);
            self.cursor = self.text.len();
        }
        self.touch();
    }

    pub fn clear_selection(&mut self) {
        self.anchor = None;
    }

    pub fn selected_range(&self) -> Option<(usize, usize)> {
        let a = self.anchor?;
        if a == self.cursor {
            None
        } else {
            Some((a.min(self.cursor), a.max(self.cursor)))
        }
    }

    pub fn selected_text(&self) -> Option<&str> {
        let (s, e) = self.selected_range()?;
        self.text.get(s..e)
    }

    fn erase_range(&mut self, start: usize, end: usize) {
        // Deleting or replacing the entire password starts a new value. Clear
        // the old bytes and reset visibility just like an explicit reset.
        if self.masked && start == 0 && end == self.text.len() {
            self.clear();
            return;
        }
        self.text.replace_range(start..end, "");
        self.cursor = start;
        self.anchor = None;
        self.touch();
    }

    /// Deletes the selected text. Every edit goes through here first, and the anchor is
    /// gone afterwards even if nothing was selected (Shift+Right at the end of the text):
    /// it would point into text the edit is about to change.
    fn delete_selection_if_any(&mut self) -> bool {
        let selected = self.selected_range();
        self.anchor = None;
        if let Some((start, end)) = selected {
            self.erase_range(start, end);
            true
        } else {
            false
        }
    }

    pub fn insert_str(&mut self, s: &str) -> bool {
        let filtered: String;
        let cleaned = if s.chars().any(char::is_control) {
            filtered = s.chars().filter(|c| !c.is_control()).collect();
            &filtered
        } else {
            s
        };
        if cleaned.is_empty() {
            return false;
        }
        self.delete_selection_if_any();
        self.text.insert_str(self.cursor, cleaned);
        self.cursor += cleaned.len();
        self.touch();
        true
    }

    pub fn backspace(&mut self) -> bool {
        if self.delete_selection_if_any() {
            return true;
        }
        if self.cursor == 0 {
            return false;
        }
        let prev = self.prev_char_boundary(self.cursor);
        self.erase_range(prev, self.cursor);
        true
    }

    pub fn delete_forward(&mut self) -> bool {
        if self.delete_selection_if_any() {
            return true;
        }
        if self.cursor >= self.text.len() {
            return false;
        }
        let next = self.next_char_boundary(self.cursor);
        self.erase_range(self.cursor, next);
        true
    }

    pub fn delete_word_backward(&mut self) -> bool {
        if self.delete_selection_if_any() {
            return true;
        }
        if self.cursor == 0 {
            return false;
        }
        let target = self.prev_word_boundary(self.cursor);
        self.erase_range(target, self.cursor);
        true
    }

    pub fn delete_word_forward(&mut self) -> bool {
        if self.delete_selection_if_any() {
            return true;
        }
        if self.cursor >= self.text.len() {
            return false;
        }
        let target = self.next_word_boundary(self.cursor);
        self.erase_range(self.cursor, target);
        true
    }

    pub fn delete_to_start(&mut self) -> bool {
        if self.masked {
            if self.text.is_empty() {
                return false;
            }
            self.clear();
            return true;
        }
        if self.cursor == 0 {
            return false;
        }
        self.erase_range(0, self.cursor);
        true
    }

    pub fn delete_to_end(&mut self) -> bool {
        if self.cursor >= self.text.len() {
            return false;
        }
        self.erase_range(self.cursor, self.text.len());
        true
    }

    pub fn move_left(&mut self, select: bool) {
        if !select {
            if let Some((start, _)) = self.selected_range() {
                self.cursor = start;
                self.anchor = None;
                self.touch();
                return;
            }
            self.anchor = None;
        } else if self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        self.cursor = self.prev_char_boundary(self.cursor);
        self.touch();
    }

    pub fn move_right(&mut self, select: bool) {
        if !select {
            if let Some((_, end)) = self.selected_range() {
                self.cursor = end;
                self.anchor = None;
                self.touch();
                return;
            }
            self.anchor = None;
        } else if self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        self.cursor = self.next_char_boundary(self.cursor);
        self.touch();
    }

    pub fn move_word_left(&mut self, select: bool) {
        if select {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else {
            self.anchor = None;
        }
        self.cursor = self.prev_word_boundary(self.cursor);
        self.touch();
    }

    pub fn move_word_right(&mut self, select: bool) {
        if select {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else {
            self.anchor = None;
        }
        self.cursor = self.next_word_boundary(self.cursor);
        self.touch();
    }

    pub fn move_home(&mut self, select: bool) {
        if select {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else {
            self.anchor = None;
        }
        self.cursor = 0;
        self.touch();
    }

    pub fn move_end(&mut self, select: bool) {
        if select {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else {
            self.anchor = None;
        }
        self.cursor = self.text.len();
        self.touch();
    }

    fn prev_char_boundary(&self, pos: usize) -> usize {
        if pos == 0 {
            return 0;
        }
        self.text[..pos]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0)
    }

    fn next_char_boundary(&self, pos: usize) -> usize {
        if pos >= self.text.len() {
            return self.text.len();
        }
        self.text[pos..]
            .chars()
            .next()
            .map(|c| pos + c.len_utf8())
            .unwrap_or(self.text.len())
    }

    fn prev_word_boundary(&self, pos: usize) -> usize {
        self.text[..pos]
            .char_indices()
            .rev()
            .skip_while(|(_, c)| !c.is_alphanumeric())
            .find(|(_, c)| !c.is_alphanumeric())
            .map_or(0, |(idx, c)| idx + c.len_utf8())
    }

    fn next_word_boundary(&self, pos: usize) -> usize {
        self.text[pos..]
            .char_indices()
            .skip_while(|(_, c)| !c.is_alphanumeric())
            .find(|(_, c)| !c.is_alphanumeric())
            .map_or(self.text.len(), |(idx, _)| pos + idx)
    }

    /// The selected text if it may leave the field: not that of a hidden password.
    fn copyable_selection(&self) -> Option<&str> {
        if self.masked && !self.revealed {
            return None;
        }
        self.selected_text()
    }

    /// Whether [`Self::copy_selection`] and [`Self::cut_selection`] have something to work
    /// on, say to grey out menu entries.
    pub fn can_copy(&self) -> bool {
        self.copyable_selection().is_some()
    }

    /// Copies the selected text to the clipboard. `false` if nothing is selected, the text
    /// is a hidden password or the clipboard cannot be reached.
    pub fn copy_selection(&self) -> bool {
        self.copyable_selection().is_some_and(write_clipboard_text)
    }

    /// Moves the selected text to the clipboard; the text stays if that fails.
    pub fn cut_selection(&mut self) -> bool {
        self.cut_selection_to(write_clipboard_text)
    }

    fn cut_selection_to(&mut self, write: impl FnOnce(&str) -> bool) -> bool {
        self.copyable_selection().is_some_and(write) && self.delete_selection_if_any()
    }

    /// Inserts the clipboard's text at the caret, replacing the selection. Waits for the
    /// program that owns the clipboard (up to about a second); to avoid that, fetch the text
    /// with [`read_clipboard_text`] on a thread and hand it to [`Self::paste_text`].
    pub fn paste(&mut self) -> bool {
        read_clipboard_text().is_some_and(|clip| self.paste_text(&clip))
    }

    /// Inserts pasted text at the caret, replacing the selection. The field has one line:
    /// only the first line with text in it is taken.
    pub fn paste_text(&mut self, clip: &str) -> bool {
        clip.lines()
            .find(|l| !l.trim().is_empty())
            .or_else(|| clip.lines().next())
            .is_some_and(|line| self.insert_str(line))
    }

    /// Processes a key press or repeat given as an XKB keysym (`Keysym::raw()`): everything
    /// [`Self::handle_key`] does, plus the older clipboard keys Ctrl+Insert, Shift+Insert and
    /// Shift+Delete.
    ///
    /// For key repeat keep a `KeyRepeater<(u32, Keysym, Option<String>)>`, start it when
    /// [`InputKey::repeats_in_text`] says so and feed what it returns into this method again
    /// with the modifiers held now.
    pub fn handle_keysym(
        &mut self,
        keysym: u32,
        utf8: Option<&str>,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) -> TextInputEvent {
        let changed = |changed: bool| {
            if changed {
                TextInputEvent::Changed
            } else {
                TextInputEvent::Moved
            }
        };
        let key = InputKey::from_keysym(keysym, utf8);
        let insert = matches!(keysym, 0xff63 | 0xff9e);
        match (ctrl, shift, alt) {
            (true, false, false) if insert => {
                self.copy_selection();
                TextInputEvent::Moved
            }
            (false, true, false) if insert => changed(self.paste()),
            (false, true, false) if key == InputKey::Delete => changed(self.cut_selection()),
            _ => self.handle_key(key, utf8, ctrl, shift, alt),
        }
    }

    /// Processes a standard editing keystroke including `Ctrl+A/C/X/V/U/K/W/Backspace/Arrows`.
    pub fn handle_key(
        &mut self,
        key: InputKey,
        utf8: Option<&str>,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) -> TextInputEvent {
        match key {
            InputKey::Return => TextInputEvent::Submitted,
            InputKey::Escape => TextInputEvent::Cancelled,
            InputKey::Left => {
                if ctrl {
                    self.move_word_left(shift);
                } else {
                    self.move_left(shift);
                }
                TextInputEvent::Moved
            }
            InputKey::Right => {
                if ctrl {
                    self.move_word_right(shift);
                } else {
                    self.move_right(shift);
                }
                TextInputEvent::Moved
            }
            InputKey::Home => {
                self.move_home(shift);
                TextInputEvent::Moved
            }
            InputKey::End => {
                self.move_end(shift);
                TextInputEvent::Moved
            }
            InputKey::BackSpace => {
                let changed = if ctrl {
                    self.delete_word_backward()
                } else {
                    self.backspace()
                };
                if changed {
                    TextInputEvent::Changed
                } else {
                    TextInputEvent::Moved
                }
            }
            InputKey::Delete => {
                let changed = if ctrl {
                    self.delete_word_forward()
                } else {
                    self.delete_forward()
                };
                if changed {
                    TextInputEvent::Changed
                } else {
                    TextInputEvent::Moved
                }
            }
            InputKey::Char(ch) if ctrl && !alt => match ch.to_ascii_lowercase() {
                'a' => {
                    self.select_all();
                    TextInputEvent::Moved
                }
                'u' => {
                    if self.delete_to_start() {
                        TextInputEvent::Changed
                    } else {
                        TextInputEvent::Moved
                    }
                }
                'k' => {
                    if self.delete_to_end() {
                        TextInputEvent::Changed
                    } else {
                        TextInputEvent::Moved
                    }
                }
                'w' => {
                    if self.delete_word_backward() {
                        TextInputEvent::Changed
                    } else {
                        TextInputEvent::Moved
                    }
                }
                'c' => {
                    self.copy_selection();
                    TextInputEvent::Moved
                }
                'x' => {
                    if self.cut_selection() {
                        TextInputEvent::Changed
                    } else {
                        TextInputEvent::Moved
                    }
                }
                'v' => {
                    if self.paste() {
                        TextInputEvent::Changed
                    } else {
                        TextInputEvent::Moved
                    }
                }
                _ => TextInputEvent::Ignored,
            },
            _ => {
                if ctrl || alt {
                    return TextInputEvent::Ignored;
                }
                if let Some(txt) = utf8 {
                    if self.insert_str(txt) {
                        return TextInputEvent::Changed;
                    }
                } else if let InputKey::Char(ch) = key {
                    let mut buf = [0u8; 4];
                    if self.insert_str(ch.encode_utf8(&mut buf)) {
                        return TextInputEvent::Changed;
                    }
                }
                TextInputEvent::Ignored
            }
        }
    }

    /// Returns the display string (bullet-masked when `masked && !revealed`) and corresponding
    /// byte offset for a source byte offset.
    fn display_text_and_map(&self) -> (String, Vec<usize>) {
        if self.masked && !self.revealed {
            let mut disp = String::new();
            let mut map = Vec::with_capacity(self.text.len() + 1);
            for (byte_idx, ch) in self.text.char_indices() {
                let disp_pos = disp.len();
                while map.len() < byte_idx + ch.len_utf8() {
                    map.push(disp_pos);
                }
                disp.push('•');
            }
            map.push(disp.len());
            (disp, map)
        } else {
            let map: Vec<usize> = (0..=self.text.len()).collect();
            (self.text.clone(), map)
        }
    }

    /// Renders the input box with horizontal scroll-to-caret, selection highlight, crisp caret,
    /// optional right-side clear/reveal button, and optional Caps Lock warning pill.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text_engine: &mut TextEngine,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        scale: f32,
        theme: &Theme,
        placeholder: &str,
        font_size: f32,
        caps_lock_warning: Option<&str>,
    ) -> TextInputDrawResult {
        self.render_internal(
            canvas,
            text_engine,
            x,
            y,
            w,
            h,
            scale,
            theme,
            placeholder,
            font_size,
            caps_lock_warning,
            true,
        )
    }

    /// Renders the input without a surrounding box or border (e.g., for command-palette headers),
    /// while keeping full caret, selection, horizontal scroll, and right-side clear button support.
    #[allow(clippy::too_many_arguments)]
    pub fn render_borderless(
        &mut self,
        canvas: &mut Canvas,
        text_engine: &mut TextEngine,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        scale: f32,
        theme: &Theme,
        placeholder: &str,
        font_size: f32,
        caps_lock_warning: Option<&str>,
    ) -> TextInputDrawResult {
        self.render_internal(
            canvas,
            text_engine,
            x,
            y,
            w,
            h,
            scale,
            theme,
            placeholder,
            font_size,
            caps_lock_warning,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_internal(
        &mut self,
        canvas: &mut Canvas,
        text_engine: &mut TextEngine,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        scale: f32,
        theme: &Theme,
        placeholder: &str,
        font_size: f32,
        caps_lock_warning: Option<&str>,
        draw_frame: bool,
    ) -> TextInputDrawResult {
        let bg = Color::from_hex(&theme.colors.bg).unwrap_or(Color::rgba(20, 23, 31, 255));
        let surface =
            Color::from_hex(&theme.colors.surface).unwrap_or(Color::rgba(26, 30, 40, 255));
        let border = Color::from_hex(&theme.colors.border).unwrap_or(Color::rgba(40, 45, 59, 255));
        let accent =
            Color::from_hex(&theme.colors.accent).unwrap_or(Color::rgba(76, 139, 245, 255));
        let text_primary =
            Color::from_hex(&theme.colors.text_primary).unwrap_or(Color::rgba(232, 236, 244, 255));
        let text_muted =
            Color::from_hex(&theme.colors.text_muted).unwrap_or(Color::rgba(96, 105, 125, 255));
        let warn = Color::from_hex(&theme.colors.warn).unwrap_or(Color::rgba(229, 160, 67, 255));

        if draw_frame {
            let r = (5.0 * scale).min(h * 0.35);
            canvas.fill_rounded_rect(x, y, w, h, r, bg);
            canvas.stroke_rounded_rect(
                x,
                y,
                w,
                h,
                r,
                if self.focused {
                    1.5 * scale
                } else {
                    1.0 * scale
                },
                if self.focused { accent } else { border },
            );
        }

        let pad_x = if draw_frame { 10.0 * scale } else { 0.0 };
        let mut right_reserved = if draw_frame { pad_x } else { 4.0 * scale };
        let mut action_rect = None;

        // Right-side action button: eye toggle in password mode, or clear `×` when non-empty.
        if self.masked || !self.text.is_empty() {
            let btn_w = if draw_frame {
                (26.0 * scale).min(h - 4.0 * scale)
            } else {
                (22.0 * scale).min(h - 4.0 * scale)
            };
            let btn_h = if draw_frame {
                (h - 6.0 * scale).max(16.0 * scale)
            } else {
                btn_w
            };
            let bx = x + w - if draw_frame { pad_x * 0.5 } else { 0.0 } - btn_w;
            let by = y + (h - btn_h) * 0.5;
            let rect = UiRect::new(bx, by, btn_w, btn_h);
            action_rect = Some(rect);
            right_reserved = (x + w - bx) + 6.0 * scale;

            let label = if self.masked {
                if self.revealed {
                    "◉"
                } else {
                    "◎"
                }
            } else {
                "×"
            };
            canvas.fill_rounded_rect(
                bx,
                by,
                btn_w,
                btn_h,
                if draw_frame { 4.0 * scale } else { 6.0 * scale },
                surface.with_alpha(if draw_frame { 170 } else { 150 }),
            );
            text_engine.draw_text(
                canvas,
                label,
                bx.round() as i32,
                by.round() as i32,
                btn_w.round() as i32,
                btn_h.round() as i32,
                TextStyle {
                    font_family: Some(&theme.typography.ui_font),
                    monospace: false,
                    size: if draw_frame {
                        font_size * 0.95
                    } else {
                        font_size * 0.88
                    },
                    bold: false,
                    color: if self.masked && self.revealed {
                        accent
                    } else {
                        text_muted
                    },
                    align: TextAlign::Center,
                },
            );
        }

        // Optional inline Caps Lock pill to the left of action button
        if let Some(caps_label) = caps_lock_warning {
            let caps_style = TextStyle {
                font_family: Some(&theme.typography.ui_font),
                monospace: false,
                size: (font_size * 0.78).max(9.0),
                bold: true,
                color: warn,
                align: TextAlign::Center,
            };
            let pill_w = text_engine.measure_width(caps_label, caps_style) + 12.0 * scale;
            let pill_h = (h - 10.0 * scale).max(16.0 * scale);
            let px = x + w - right_reserved - pill_w - 4.0 * scale;
            let py = y + (h - pill_h) * 0.5;
            if px > x + pad_x + 40.0 * scale {
                canvas.fill_rounded_rect(px, py, pill_w, pill_h, 4.0 * scale, warn.with_alpha(38));
                canvas.stroke_rounded_rect(
                    px,
                    py,
                    pill_w,
                    pill_h,
                    4.0 * scale,
                    1.0,
                    warn.with_alpha(140),
                );
                text_engine.draw_text(
                    canvas,
                    caps_label,
                    px.round() as i32,
                    py.round() as i32,
                    pill_w.round() as i32,
                    pill_h.round() as i32,
                    caps_style,
                );
                right_reserved += pill_w + 8.0 * scale;
            }
        }

        let inner_x = x + pad_x;
        let inner_w = (w - pad_x - right_reserved).max(16.0 * scale);

        let text_style = TextStyle {
            font_family: Some(&theme.typography.ui_font),
            monospace: false,
            size: font_size,
            bold: false,
            color: text_primary,
            align: TextAlign::Left,
        };

        if self.text.is_empty() {
            self.scroll_x = 0.0;
            if !placeholder.is_empty() {
                text_engine.draw_text_ellipsized(
                    canvas,
                    placeholder,
                    inner_x.round() as i32,
                    y.round() as i32,
                    inner_w.round() as i32,
                    h.round() as i32,
                    TextStyle {
                        color: text_muted,
                        ..text_style
                    },
                );
            }
            if self.focused {
                let caret_h = (font_size * 1.25).min(h - 8.0 * scale);
                let caret_y = y + (h - caret_h) * 0.5;
                canvas.fill_rect(inner_x, caret_y, (1.8 * scale).max(1.5), caret_h, accent);
            }
        } else {
            let (disp, map) = self.display_text_and_map();
            let caret_disp = map[self.cursor.min(self.text.len())];
            let caret_x_abs = text_engine.measure_width(&disp[..caret_disp], text_style);
            let total_w = text_engine.measure_width(&disp, text_style);

            // Keep caret comfortably visible inside `[0, inner_w]`
            let margin = 8.0 * scale;
            if caret_x_abs - self.scroll_x > inner_w - margin {
                self.scroll_x = (caret_x_abs - (inner_w - margin)).max(0.0);
            } else if caret_x_abs - self.scroll_x < margin && self.scroll_x > 0.0 {
                self.scroll_x = (caret_x_abs - margin).max(0.0);
            }
            let max_scroll = (total_w - inner_w + margin).max(0.0);
            if self.scroll_x > max_scroll {
                self.scroll_x = max_scroll;
            }

            // Selection highlight
            if let Some((sel_s, sel_e)) = self.selected_range() {
                let ds = map[sel_s.min(self.text.len())];
                let de = map[sel_e.min(self.text.len())];
                let sx0 = (inner_x + text_engine.measure_width(&disp[..ds], text_style)
                    - self.scroll_x)
                    .clamp(inner_x, inner_x + inner_w);
                let sx1 = (inner_x + text_engine.measure_width(&disp[..de], text_style)
                    - self.scroll_x)
                    .clamp(inner_x, inner_x + inner_w);
                if sx1 > sx0 + 0.5 {
                    let sel_h = (font_size * 1.32).min(h - 6.0 * scale);
                    let sel_y = y + (h - sel_h) * 0.5;
                    canvas.fill_rounded_rect(
                        sx0,
                        sel_y,
                        sx1 - sx0,
                        sel_h,
                        2.0 * scale,
                        accent.with_alpha(85),
                    );
                }
            }

            // Draw text shifted by `-scroll_x`, clipped cleanly to `[inner_x, inner_x + inner_w]`.
            let clip_x = inner_x.round() as i32;
            let clip_w = inner_w.round() as i32;
            if self.scroll_x <= 0.5 {
                text_engine.draw_text(
                    canvas,
                    &disp,
                    clip_x,
                    y.round() as i32,
                    clip_w,
                    h.round() as i32,
                    text_style,
                );
            } else {
                // Only the part from the first (partly) visible glyph on is drawn, at the
                // position it has in the whole text: that keeps it under the caret and the
                // selection, which are placed by `scroll_x` as well.
                let start_byte = text_engine.byte_offset_for_x(
                    &disp,
                    (self.scroll_x - 4.0 * scale).max(0.0),
                    text_style,
                );
                let prefix_w = text_engine.measure_width(&disp[..start_byte], text_style);
                let text_x = (inner_x - self.scroll_x + prefix_w).round() as i32;
                let clip_x1 = clip_x + clip_w;
                text_engine.draw_text_clipped(
                    canvas,
                    &disp[start_byte..],
                    text_x,
                    y.round() as i32,
                    (clip_x1 - text_x).max(3),
                    h.round() as i32,
                    clip_x,
                    clip_x1,
                    text_style,
                );
            }

            // Caret
            if self.focused {
                let cx =
                    (inner_x + caret_x_abs - self.scroll_x).clamp(inner_x, inner_x + inner_w - 2.0);
                let caret_h = (font_size * 1.25).min(h - 8.0 * scale);
                let caret_y = y + (h - caret_h) * 0.5;
                canvas.fill_rect(cx, caret_y, (1.8 * scale).max(1.5), caret_h, accent);
            }
        }

        TextInputDrawResult {
            box_rect: UiRect::new(x, y, w, h),
            action_rect,
        }
    }
}

/// Interactive vertical scrollbar geometry and hit/drag calculation.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScrollbarMetrics {
    pub track: UiRect,
    pub thumb: UiRect,
    pub total_items: usize,
    pub visible_items: usize,
    pub max_offset: usize,
    pub offset: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollbarHit {
    None,
    Thumb,
    TrackAbove,
    TrackBelow,
}

impl ScrollbarMetrics {
    /// Computes scrollbar geometry. Returns `None` if all content fits (`total_items <= visible_items`).
    #[allow(clippy::too_many_arguments)]
    pub fn compute(
        track_x: f32,
        track_y: f32,
        track_w: f32,
        track_h: f32,
        total_items: usize,
        visible_items: usize,
        offset: usize,
        min_thumb_h: f32,
    ) -> Option<Self> {
        if visible_items == 0 || total_items <= visible_items || track_h <= 4.0 {
            return None;
        }
        let max_offset = total_items - visible_items;
        let offset = offset.min(max_offset);
        let ratio = (visible_items as f32 / total_items as f32).clamp(0.05, 1.0);
        let thumb_h = (track_h * ratio).clamp(min_thumb_h.min(track_h * 0.6), track_h);
        let travel = (track_h - thumb_h).max(0.0);
        let frac = if max_offset > 0 {
            offset as f32 / max_offset as f32
        } else {
            0.0
        };
        let thumb_y = track_y + travel * frac;
        Some(Self {
            track: UiRect::new(track_x, track_y, track_w, track_h),
            thumb: UiRect::new(track_x, thumb_y, track_w, thumb_h),
            total_items,
            visible_items,
            max_offset,
            offset,
        })
    }

    pub fn hit_test(&self, px: f32, py: f32, slop: f32) -> ScrollbarHit {
        if px < self.track.x - slop
            || px > self.track.x + self.track.w + slop
            || py < self.track.y
            || py > self.track.y + self.track.h
        {
            return ScrollbarHit::None;
        }
        if py >= self.thumb.y && py <= self.thumb.y + self.thumb.h {
            ScrollbarHit::Thumb
        } else if py < self.thumb.y {
            ScrollbarHit::TrackAbove
        } else {
            ScrollbarHit::TrackBelow
        }
    }

    /// Maps a pointer Y coordinate (minus initial `grab_offset_y` within the thumb) to a scroll offset.
    pub fn offset_for_pointer(&self, pointer_y: f32, grab_offset_y: f32) -> usize {
        let travel = (self.track.h - self.thumb.h).max(1.0);
        let thumb_top = (pointer_y - grab_offset_y - self.track.y).clamp(0.0, travel);
        ((thumb_top / travel) * self.max_offset as f32).round() as usize
    }

    /// Renders a clean theme-aware pill scrollbar track + thumb.
    pub fn render(&self, canvas: &mut Canvas, hovered: bool, dragging: bool, theme: &Theme) {
        let border = Color::from_hex(&theme.colors.border).unwrap_or(Color::rgba(60, 70, 90, 255));
        let accent =
            Color::from_hex(&theme.colors.accent).unwrap_or(Color::rgba(76, 139, 245, 255));
        let muted =
            Color::from_hex(&theme.colors.text_muted).unwrap_or(Color::rgba(110, 120, 140, 255));

        let radius = self.track.w * 0.5;
        canvas.fill_rounded_rect(
            self.track.x,
            self.track.y,
            self.track.w,
            self.track.h,
            radius,
            border.with_alpha(55),
        );
        let thumb_col = if dragging {
            accent
        } else if hovered {
            accent.with_alpha(200)
        } else {
            muted.with_alpha(160)
        };
        canvas.fill_rounded_rect(
            self.thumb.x,
            self.thumb.y,
            self.thumb.w,
            self.thumb.h,
            radius,
            thumb_col,
        );
    }
}

/// Draws a smooth animated loading spinner arc centered at `(cx, cy)`.
pub fn draw_spinner(
    canvas: &mut Canvas,
    cx: f32,
    cy: f32,
    radius: f32,
    stroke_w: f32,
    elapsed_secs: f32,
    color: Color,
) {
    let track = color.with_alpha((color.a as f32 * 0.22).round() as u8);
    canvas.draw_arc(cx, cy, radius, 0.0, std::f32::consts::TAU, stroke_w, track);
    let start = (elapsed_secs * 5.2) % std::f32::consts::TAU;
    canvas.draw_arc(
        cx,
        cy,
        radius,
        start,
        std::f32::consts::PI * 1.15,
        stroke_w,
        color,
    );
}

/// Renders a centered modal confirmation overlay (scrim + card + wrapped message + Cancel & Confirm
/// buttons), returning `(confirm_rect, cancel_rect)` for hit-testing.
#[allow(clippy::too_many_arguments)]
pub fn draw_confirm_modal(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    win_w: f32,
    win_h: f32,
    scale: f32,
    theme: &Theme,
    title: &str,
    message: &str,
    confirm_label: &str,
    cancel_label: &str,
    destructive: bool,
    hovered_confirm: bool,
    hovered_cancel: bool,
) -> (UiRect, UiRect) {
    let (confirm, cancel, _) = draw_modal(
        canvas,
        text_engine,
        win_w,
        win_h,
        scale,
        theme,
        title,
        message,
        confirm_label,
        cancel_label,
        None,
        destructive,
        hovered_confirm,
        hovered_cancel,
    );
    (confirm, cancel)
}

/// [`draw_confirm_modal`] with a second way out between Cancel and Confirm (say "Reload"
/// next to "Overwrite"). Returns `(confirm_rect, alt_rect, cancel_rect)`.
#[allow(clippy::too_many_arguments)]
pub fn draw_choice_modal(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    win_w: f32,
    win_h: f32,
    scale: f32,
    theme: &Theme,
    title: &str,
    message: &str,
    confirm_label: &str,
    alt_label: &str,
    cancel_label: &str,
    destructive: bool,
    hovered_confirm: bool,
    hovered_alt: bool,
    hovered_cancel: bool,
) -> (UiRect, UiRect, UiRect) {
    let (confirm, cancel, alt) = draw_modal(
        canvas,
        text_engine,
        win_w,
        win_h,
        scale,
        theme,
        title,
        message,
        confirm_label,
        cancel_label,
        Some((alt_label, hovered_alt)),
        destructive,
        hovered_confirm,
        hovered_cancel,
    );
    (confirm, alt.unwrap_or(cancel), cancel)
}

/// The modal behind [`draw_confirm_modal`] and [`draw_choice_modal`]; `alt` is the label
/// and hover state of the optional middle button.
#[allow(clippy::too_many_arguments)]
fn draw_modal(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    win_w: f32,
    win_h: f32,
    scale: f32,
    theme: &Theme,
    title: &str,
    message: &str,
    confirm_label: &str,
    cancel_label: &str,
    alt: Option<(&str, bool)>,
    destructive: bool,
    hovered_confirm: bool,
    hovered_cancel: bool,
) -> (UiRect, UiRect, Option<UiRect>) {
    let surface = Color::from_hex(&theme.colors.surface).unwrap_or(Color::rgba(26, 30, 40, 255));
    let bg = Color::from_hex(&theme.colors.bg).unwrap_or(Color::rgba(20, 23, 31, 255));
    let border = Color::from_hex(&theme.colors.border).unwrap_or(Color::rgba(40, 45, 59, 255));
    let accent = Color::from_hex(&theme.colors.accent).unwrap_or(Color::rgba(76, 139, 245, 255));
    let accent_text = Color::from_hex(&theme.colors.accent_text).unwrap_or(Color::WHITE);
    let err = Color::from_hex(&theme.colors.err).unwrap_or(Color::rgba(229, 91, 105, 255));
    let text_primary =
        Color::from_hex(&theme.colors.text_primary).unwrap_or(Color::rgba(232, 236, 244, 255));
    let text_secondary =
        Color::from_hex(&theme.colors.text_secondary).unwrap_or(Color::rgba(154, 163, 181, 255));

    // Backdrop scrim
    canvas.fill_rect(0.0, 0.0, win_w, win_h, Color::rgba(0, 0, 0, 145));

    let pad = 18.0 * scale;
    // Three buttons need more room than two.
    let wanted_w = if alt.is_some() { 440.0 } else { 380.0 };
    let card_w = (wanted_w * scale).min((win_w - 32.0 * scale).max(240.0 * scale));
    let body_style = TextStyle {
        font_family: Some(&theme.typography.ui_font),
        monospace: false,
        size: 12.5 * scale,
        bold: false,
        color: text_secondary,
        align: TextAlign::Left,
    };
    let msg_h = text_engine
        .measure_wrapped_height(
            message,
            (card_w - pad * 2.0).round() as i32,
            1.38,
            body_style,
        )
        .max((24.0 * scale) as i32) as f32;
    let btn_h = 32.0 * scale;
    let card_h = (pad + 26.0 * scale + 8.0 * scale + msg_h + 18.0 * scale + btn_h + pad)
        .min((win_h - 24.0 * scale).max(140.0 * scale));
    let cx = (win_w - card_w) * 0.5;
    let cy = (win_h - card_h) * 0.5;
    let radius = (theme.geometry.popover_radius as f32 * scale).max(6.0 * scale);

    let shadow_alpha = (theme.effects.shadow_strength.clamp(0.1, 0.85) * 185.0).round() as u8;
    canvas.fill_rounded_rect(
        cx,
        cy + 4.0 * scale,
        card_w,
        card_h,
        radius,
        Color::rgba(0, 0, 0, shadow_alpha),
    );
    canvas.fill_rounded_rect(cx, cy, card_w, card_h, radius, surface);
    canvas.stroke_rounded_rect(
        cx,
        cy,
        card_w,
        card_h,
        radius,
        (theme.geometry.border_width.max(1) as f32) * scale,
        border,
    );

    // Title
    text_engine.draw_text_ellipsized(
        canvas,
        title,
        (cx + pad).round() as i32,
        (cy + pad).round() as i32,
        (card_w - pad * 2.0).round() as i32,
        (24.0 * scale).round() as i32,
        TextStyle {
            font_family: Some(&theme.typography.ui_font),
            monospace: false,
            size: 14.5 * scale,
            bold: true,
            color: text_primary,
            align: TextAlign::Left,
        },
    );

    // Wrapped body message
    let msg_y = cy + pad + 32.0 * scale;
    let avail_msg_h = (cy + card_h - pad - btn_h - 14.0 * scale - msg_y).max(20.0 * scale);
    text_engine.draw_text_wrapped(
        canvas,
        message,
        (cx + pad).round() as i32,
        msg_y.round() as i32,
        (card_w - pad * 2.0).round() as i32,
        avail_msg_h.round() as i32,
        1.38,
        body_style,
    );

    // Buttons (Cancel on left, Confirm on right)
    let btn_gap = 10.0 * scale;
    let btn_y = cy + card_h - pad - btn_h;
    let btn_style = TextStyle {
        font_family: Some(&theme.typography.ui_font),
        monospace: false,
        size: 12.5 * scale,
        bold: true,
        color: accent_text,
        align: TextAlign::Center,
    };
    // With a third button each one gets at most a third of the row.
    let (confirm_max, cancel_max) = if alt.is_some() {
        let third = (card_w - pad * 2.0 - btn_gap * 2.0) / 3.0;
        (third, third)
    } else {
        (card_w * 0.48, card_w * 0.42)
    };
    let confirm_w = (text_engine.measure_width(confirm_label, btn_style) + 28.0 * scale)
        .clamp((92.0 * scale).min(confirm_max), confirm_max);
    let cancel_w = (text_engine.measure_width(cancel_label, btn_style) + 28.0 * scale)
        .clamp((84.0 * scale).min(cancel_max), cancel_max);
    let confirm_x = cx + card_w - pad - confirm_w;
    let br = 5.0 * scale;

    // Optional middle button, styled like Cancel
    let mut alt_rect = None;
    let mut cancel_right = confirm_x - btn_gap;
    if let Some((alt_label, hovered_alt)) = alt {
        let alt_w = (text_engine.measure_width(alt_label, btn_style) + 28.0 * scale)
            .clamp((84.0 * scale).min(cancel_max), cancel_max);
        let alt_x = cancel_right - alt_w;
        canvas.fill_rounded_rect(
            alt_x,
            btn_y,
            alt_w,
            btn_h,
            br,
            if hovered_alt { border } else { bg },
        );
        canvas.stroke_rounded_rect(alt_x, btn_y, alt_w, btn_h, br, 1.0 * scale, border);
        text_engine.draw_text(
            canvas,
            alt_label,
            alt_x.round() as i32,
            btn_y.round() as i32,
            alt_w.round() as i32,
            btn_h.round() as i32,
            TextStyle {
                color: text_primary,
                bold: false,
                ..btn_style
            },
        );
        alt_rect = Some(UiRect::new(alt_x, btn_y, alt_w, btn_h));
        cancel_right = alt_x - btn_gap;
    }
    let cancel_x = cancel_right - cancel_w;

    // Cancel button
    canvas.fill_rounded_rect(
        cancel_x,
        btn_y,
        cancel_w,
        btn_h,
        br,
        if hovered_cancel { border } else { bg },
    );
    canvas.stroke_rounded_rect(cancel_x, btn_y, cancel_w, btn_h, br, 1.0 * scale, border);
    text_engine.draw_text(
        canvas,
        cancel_label,
        cancel_x.round() as i32,
        btn_y.round() as i32,
        cancel_w.round() as i32,
        btn_h.round() as i32,
        TextStyle {
            color: text_primary,
            bold: false,
            ..btn_style
        },
    );

    // Confirm button
    let confirm_bg = if destructive {
        if hovered_confirm {
            Color::rgba(
                err.r.saturating_add(18),
                err.g.saturating_add(12),
                err.b.saturating_add(12),
                255,
            )
        } else {
            err
        }
    } else if hovered_confirm {
        accent.with_alpha(230)
    } else {
        accent
    };
    let destructive_fg = {
        let lum = 0.299 * (confirm_bg.r as f32)
            + 0.587 * (confirm_bg.g as f32)
            + 0.114 * (confirm_bg.b as f32);
        if lum >= 145.0 {
            Color::rgba(17, 19, 25, 255)
        } else {
            Color::WHITE
        }
    };
    canvas.fill_rounded_rect(confirm_x, btn_y, confirm_w, btn_h, br, confirm_bg);
    text_engine.draw_text(
        canvas,
        confirm_label,
        confirm_x.round() as i32,
        btn_y.round() as i32,
        confirm_w.round() as i32,
        btn_h.round() as i32,
        TextStyle {
            color: if destructive {
                destructive_fg
            } else {
                accent_text
            },
            ..btn_style
        },
    );

    (
        UiRect::new(confirm_x, btn_y, confirm_w, btn_h),
        UiRect::new(cancel_x, btn_y, cancel_w, btn_h),
        alt_rect,
    )
}

/// Queries the active [`Theme`] from `vexel-wm` over its Unix JSON-RPC socket.
pub fn query_wm_theme() -> Option<Theme> {
    let mut stream = UnixStream::connect(default_socket_path()).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    let req = IpcRequest::new(1, IpcMethod::GetTheme);
    let mut line = serde_json::to_string(&req).ok()?;
    line.push('\n');
    stream.write_all(line.as_bytes()).ok()?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).ok()?;
    let resp: IpcResponse = serde_json::from_str(&resp_line).ok()?;
    serde_json::from_value(resp.result?).ok()
}

/// Queries the active locale from `vexel-wm` over its Unix JSON-RPC socket.
pub fn query_wm_locale() -> Option<LocaleStateInfo> {
    let mut stream = UnixStream::connect(default_socket_path()).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    let req = IpcRequest::new(2, IpcMethod::GetLocale);
    let mut line = serde_json::to_string(&req).ok()?;
    line.push('\n');
    stream.write_all(line.as_bytes()).ok()?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).ok()?;
    let resp: IpcResponse = serde_json::from_str(&resp_line).ok()?;
    serde_json::from_value(resp.result?).ok()
}

/// Copies plain UTF-8 text to the Wayland clipboard via `vexel-wm` native IPC first,
/// falling back to `wl-copy`.
pub fn write_clipboard_text(text: &str) -> bool {
    set_wm_clipboard(Some(text), None) || vexel_protocol::sys::wl_copy(text.as_bytes(), None)
}

/// Wait for the compositor to accept the selection. In particular, a successful
/// socket write does not mean the WM could read the PNG or accepted its size.
pub fn set_wm_clipboard(text: Option<&str>, png: Option<&std::path::Path>) -> bool {
    let Ok(mut stream) = UnixStream::connect(default_socket_path()) else {
        return false;
    };
    let timeout = Some(Duration::from_millis(300));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);
    let req = IpcRequest::new(
        1,
        IpcMethod::SetClipboard {
            text: text.map(str::to_owned),
            png_path: png.and_then(|path| path.to_str()).map(str::to_owned),
        },
    );
    let Ok(line) = serde_json::to_string(&req) else {
        return false;
    };
    if writeln!(stream, "{line}").is_err() {
        return false;
    }
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).is_ok() && clipboard_accepted(&reply)
}

fn clipboard_accepted(reply: &str) -> bool {
    serde_json::from_str::<IpcResponse>(reply)
        .is_ok_and(|r| r.id == 1 && r.error.is_none() && r.result.is_some_and(|v| v["ok"] == true))
}

fn run_wl_paste_with_timeout(args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new("wl-paste")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let bytes = rx.recv_timeout(Duration::from_millis(50)).ok()?;
                return String::from_utf8(bytes).ok();
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Reads plain UTF-8 text from the Wayland clipboard via `wl-paste` (timeout-bounded).
pub fn read_clipboard_text() -> Option<String> {
    run_wl_paste_with_timeout(
        &["--no-newline", "--type", "text/plain;charset=utf-8"],
        Duration::from_millis(450),
    )
    .or_else(|| run_wl_paste_with_timeout(&["--no-newline"], Duration::from_millis(450)))
}

/// Sends a fire-and-forget Freedesktop desktop notification (`notify-send` / `gdbus` fallback)
/// without blocking the caller's UI event loop.
pub fn send_desktop_notification(app_name: &str, summary: &str, body: &str) {
    let app = app_name.to_string();
    let sum = summary.to_string();
    let b = body.to_string();
    std::thread::spawn(move || send_desktop_notification_and_wait(&app, &sum, &b));
}

/// Like [`send_desktop_notification`], but returns once the notification is handed over. For
/// programs that quit right afterwards: the end of the process also ends the thread that would
/// have sent it.
pub fn send_desktop_notification_and_wait(app_name: &str, summary: &str, body: &str) {
    let ok = Command::new("notify-send")
        .args(["-a", app_name, summary, body])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        let _ = Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.Notifications",
                "--object-path",
                "/org/freedesktop/Notifications",
                "--method",
                "org.freedesktop.Notifications.Notify",
                app_name,
                "0",
                "",
                summary,
                body,
                "[]",
                "{}",
                "3500",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_input_utf8_cursor_selection_and_word_delete() {
        let mut inp = TextInput::new();
        assert_eq!(
            inp.handle_key(InputKey::Other, Some("Hallo Welt äöü"), false, false, false),
            TextInputEvent::Changed
        );
        assert_eq!(inp.text(), "Hallo Welt äöü");
        // Ctrl+Left moves to start of "äöü"
        inp.handle_key(InputKey::Left, None, true, false, false);
        // Ctrl+Backspace deletes "Welt "
        inp.handle_key(InputKey::BackSpace, None, true, false, false);
        assert_eq!(inp.text(), "Hallo äöü");
        // Ctrl+A then type replaces selection
        inp.handle_key(InputKey::Char('a'), None, true, false, false);
        assert_eq!(inp.selected_text(), Some("Hallo äöü"));
        inp.handle_key(InputKey::Other, Some("Neu"), false, false, false);
        assert_eq!(inp.text(), "Neu");
        // Home + Shift+Right selects 'N', Delete removes it
        inp.handle_key(InputKey::Home, None, false, false, false);
        inp.handle_key(InputKey::Right, None, false, true, false);
        assert_eq!(inp.selected_text(), Some("N"));
        inp.handle_key(InputKey::Delete, None, false, false, false);
        assert_eq!(inp.text(), "eu");
        // End + Ctrl+U clears to start
        inp.handle_key(InputKey::End, None, false, false, false);
        inp.handle_key(InputKey::Char('u'), None, true, false, false);
        assert!(inp.is_empty());
    }

    #[test]
    fn keysyms_map_to_keys_and_know_whether_they_repeat() {
        for (sym, utf8, key) in [
            (0xff51, None, InputKey::Left),
            (0xff96, None, InputKey::Left),
            (0xff9f, None, InputKey::Delete),
            (0xff8d, Some("\r"), InputKey::Return),
            (0xfe20, None, InputKey::Tab),
            (0xff1b, Some("\u{1b}"), InputKey::Escape),
            (0xe4, Some("ä"), InputKey::Char('ä')),
            // Keypad 7 with Num Lock.
            (0xffb7, Some("7"), InputKey::Char('7')),
            // Ctrl+V types a control character.
            (0x76, Some("\u{16}"), InputKey::Char('v')),
            // Shift alone.
            (0xffe1, None, InputKey::Other),
        ] {
            assert_eq!(InputKey::from_keysym(sym, utf8), key, "{sym:#x}");
        }
        assert!(InputKey::Char('a').repeats_in_text(false, false));
        assert!(InputKey::BackSpace.repeats_in_text(true, false));
        assert!(InputKey::Char('w').repeats_in_text(true, false));
        for key in [InputKey::Char('v'), InputKey::Char('x'), InputKey::Return] {
            assert!(!key.repeats_in_text(true, false));
        }
        for key in [InputKey::Return, InputKey::Escape, InputKey::Other] {
            assert!(!key.repeats_in_text(false, false));
        }
    }

    #[test]
    fn copying_requires_an_acknowledgement_from_the_wm() {
        let reply = |r| serde_json::to_string(&r).unwrap();
        assert!(clipboard_accepted(&reply(IpcResponse::ok(
            1,
            serde_json::json!({"ok":true})
        ))));
        assert!(!clipboard_accepted(&reply(IpcResponse::err(
            1,
            -32602,
            "image too large"
        ))));
        assert!(!clipboard_accepted(&reply(IpcResponse::ok(
            1,
            serde_json::json!({"ok":false})
        ))));
        assert!(!clipboard_accepted(""));
    }

    #[test]
    fn word_jumps_stop_at_utf8_boundaries_with_multibyte_separators() {
        let mut input = TextInput::with_text("  Grüße—東京!  ");
        input.move_home(false);
        for prefix in [
            "  Grüße",
            "  Grüße—東京",
            "  Grüße—東京!  ",
            "  Grüße—東京!  ",
        ] {
            input.move_word_right(false);
            assert_eq!(input.cursor(), prefix.len());
        }
        for prefix in ["  Grüße—", "  ", "", ""] {
            input.move_word_left(false);
            assert_eq!(input.cursor(), prefix.len());
        }
    }

    #[test]
    fn resetting_a_password_hides_the_next_value_and_debug_always_redacts_it() {
        let mut password = TextInput::new_password();
        password.insert_str("first-password");
        password.toggle_reveal();
        assert!(!format!("{password:?}").contains("first-password"));
        password.clear();
        password.insert_str("next-password");
        password.select_all();
        assert!(!password.revealed);
        assert!(!password.can_copy());
        password.toggle_reveal();
        password.set_text("replacement");
        assert!(!password.revealed);
        assert!(!format!("{password:?}").contains("replacement"));
    }

    #[test]
    fn deleting_the_whole_password_hides_the_next_value() {
        let revealed = || {
            let mut password = TextInput::new_password();
            password.set_text("ä");
            password.toggle_reveal();
            password
        };
        for edit in [
            TextInput::backspace,
            TextInput::delete_word_backward,
            TextInput::delete_forward,
            TextInput::delete_word_forward,
            TextInput::delete_to_end,
        ] {
            let mut password = revealed();
            if !edit(&mut password) {
                password.move_home(false);
                assert!(edit(&mut password));
            }
            assert!(password.is_empty());
            password.insert_str("new");
            password.select_all();
            assert!(!password.revealed);
            assert!(!password.can_copy());
        }

        let mut password = revealed();
        password.insert_str("x");
        password.backspace();
        assert!(
            password.revealed,
            "a partial edit keeps the chosen visibility"
        );
        password.select_all();
        assert!(password.paste_text("replacement"));
        assert!(!password.revealed);
    }

    #[test]
    fn cut_keeps_the_text_unless_the_clipboard_has_it() {
        let mut inp = TextInput::with_text("eins zwei");
        assert!(!inp.can_copy());
        assert!(
            !inp.cut_selection_to(|_| unreachable!()),
            "nothing selected"
        );
        inp.move_word_left(true);
        assert!(inp.can_copy());
        assert!(!inp.cut_selection_to(|_| false));
        assert_eq!(inp.text(), "eins zwei");
        assert_eq!(inp.selected_text(), Some("zwei"));
        assert!(inp.cut_selection_to(|t| t == "zwei"));
        assert_eq!(inp.text(), "eins ");

        // A password only while it is shown.
        let mut pw = TextInput::new_password();
        pw.set_text("geheim");
        pw.select_all();
        assert!(!pw.can_copy());
        assert!(!pw.cut_selection_to(|_| unreachable!()));
        pw.toggle_reveal();
        assert!(pw.can_copy());

        // Shift+Delete cuts; without a selection it does not delete anything.
        let mut inp = TextInput::with_text("abc");
        inp.move_home(false);
        assert_eq!(
            inp.handle_keysym(0xffff, None, false, true, false),
            TextInputEvent::Moved
        );
        assert_eq!(
            inp.handle_keysym(0xffff, None, false, false, false),
            TextInputEvent::Changed
        );
        assert_eq!(inp.text(), "bc");
    }

    #[test]
    fn pasting_takes_the_first_line_with_text() {
        let mut inp = TextInput::with_text("ab");
        inp.move_left(true);
        assert!(inp.paste_text("\n  \nx\ty\r\nzweite\n"));
        assert_eq!(inp.text(), "axy");
        assert!(!inp.paste_text(""));
        assert!(!inp.paste_text("\n"));
        assert!(inp.paste_text(" "));
        assert_eq!(inp.text(), "axy ");
    }

    #[test]
    fn an_empty_selection_never_outlives_an_edit() {
        // Shift+Right / Shift+End at the end of the text start a selection of nothing.
        for key in [InputKey::Right, InputKey::End] {
            let mut inp = TextInput::with_text("abc");
            inp.handle_key(key, None, false, true, false);
            assert_eq!(inp.selected_range(), None);
            for ch in ["x", "y", "z"] {
                inp.handle_key(InputKey::Other, Some(ch), false, false, false);
            }
            assert_eq!(inp.text(), "abcxyz");

            let mut inp = TextInput::with_text("abc");
            inp.handle_key(key, None, false, true, false);
            inp.handle_key(InputKey::BackSpace, None, false, false, false);
            inp.handle_key(InputKey::BackSpace, None, false, false, false);
            assert_eq!(inp.text(), "a");
        }
        // Selecting a character and giving it back leaves nothing selected either.
        let mut inp = TextInput::new_password();
        inp.set_text("abä");
        inp.handle_key(InputKey::Left, None, false, true, false);
        inp.handle_key(InputKey::Right, None, false, true, false);
        inp.handle_key(InputKey::BackSpace, None, true, false, false);
        inp.handle_key(InputKey::Other, Some("q"), false, false, false);
        inp.handle_key(InputKey::Other, Some("r"), false, false, false);
        assert_eq!(inp.text(), "qr");
        // Same at the start with the forward deletes.
        let mut inp = TextInput::with_text("äbc def");
        inp.handle_key(InputKey::Home, None, false, false, false);
        inp.handle_key(InputKey::Left, None, false, true, false);
        inp.handle_key(InputKey::Delete, None, false, false, false);
        inp.handle_key(InputKey::Delete, None, true, false, false);
        assert_eq!(inp.text(), " def");
        inp.handle_key(InputKey::Right, None, false, true, false);
        assert_eq!(inp.selected_text(), Some(" "));
    }

    /// Renders `inp` frameless into a 200 px wide field on black with pure-colour tokens: returns
    /// `(caret_x, rightmost_text_ink_x)`: caret pixels are red, text pixels green.
    fn caret_and_text_edge(inp: &mut TextInput, text: &mut TextEngine) -> (i32, i32) {
        let mut theme =
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-mocha.toml")).unwrap();
        theme.colors.bg = "#000000".into();
        theme.colors.surface = "#000000".into();
        theme.colors.border = "#000000".into();
        theme.colors.text_muted = "#000000".into();
        theme.colors.accent = "#ff0000".into();
        theme.colors.text_primary = "#00ff00".into();
        inp.focused = false;
        let mut canvas = Canvas::new(220, 40).unwrap();
        canvas.clear(Color::BLACK);
        inp.render_borderless(
            &mut canvas,
            text,
            10.0,
            4.0,
            200.0,
            32.0,
            1.0,
            &theme,
            "",
            14.0,
            None,
        );
        let mut text_edge = -1;
        for (i, px) in canvas.as_rgba_bytes().as_chunks::<4>().0.iter().enumerate() {
            if px[1] > 120 && px[0] < 60 {
                text_edge = text_edge.max((i % 220) as i32);
            }
        }
        inp.focused = true;
        canvas.clear(Color::BLACK);
        inp.render_borderless(
            &mut canvas,
            text,
            10.0,
            4.0,
            200.0,
            32.0,
            1.0,
            &theme,
            "",
            14.0,
            None,
        );
        let mut caret_x = -1;
        for (i, px) in canvas.as_rgba_bytes().as_chunks::<4>().0.iter().enumerate() {
            if px[0] > 200 && px[1] < 60 {
                caret_x = caret_x.max((i % 220) as i32);
            }
        }
        (caret_x, text_edge)
    }

    #[test]
    fn scrolled_text_input_keeps_caret_at_the_text_end() {
        let mut text = TextEngine::new();
        // Fits: the caret sits right behind the last glyph.
        let mut short = TextInput::with_text("HHHH");
        let (caret, edge) = caret_and_text_edge(&mut short, &mut text);
        assert!(caret > 0 && edge > 0);
        assert!((caret - edge).abs() <= 3, "caret {caret}, text ends {edge}");

        // Wider than the field: scrolled, and the caret still follows the last glyph for
        // every length (the first visible glyph is cut at a different place each time).
        for n in 30..42 {
            let mut long = TextInput::with_text("H".repeat(n));
            let (caret, edge) = caret_and_text_edge(&mut long, &mut text);
            assert!(caret > 0 && edge > 0);
            assert!(
                (caret - edge).abs() <= 3,
                "{n} chars: caret {caret}, text ends {edge}"
            );
        }
    }

    #[test]
    fn scrollbar_metrics_compute_and_drag_roundtrip() {
        assert!(ScrollbarMetrics::compute(0.0, 0.0, 8.0, 200.0, 5, 10, 0, 24.0).is_none());
        let sb = ScrollbarMetrics::compute(100.0, 10.0, 8.0, 200.0, 50, 10, 20, 24.0).unwrap();
        assert_eq!(sb.max_offset, 40);
        assert_eq!(
            sb.hit_test(104.0, sb.thumb.y + 4.0, 4.0),
            ScrollbarHit::Thumb
        );
        assert_eq!(sb.hit_test(104.0, 12.0, 4.0), ScrollbarHit::TrackAbove);
        assert_eq!(sb.hit_test(104.0, 205.0, 4.0), ScrollbarHit::TrackBelow);
        assert_eq!(sb.offset_for_pointer(10.0, 0.0), 0);
        assert_eq!(sb.offset_for_pointer(210.0, 0.0), 40);
    }
}
