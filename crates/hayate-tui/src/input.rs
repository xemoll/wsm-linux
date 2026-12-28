//! Single-line text editor used by search, clone and command-palette prompts.
//!
//! The editor stores a `String` plus a cursor measured in characters (not
//! bytes) so that UTF-8 text from VM names, search queries and typed text is
//! handled without ever slicing in the middle of a multi-byte code point.

/// A small, dependency-free line editor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputLine {
    value: String,
    /// Cursor position in characters, always in `0..=char_count`.
    cursor: usize,
}

impl InputLine {
    /// Create an empty input.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create an input pre-filled with `text` and the cursor at the end.
    pub fn with_text(text: impl Into<String>) -> Self {
        let value = text.into();
        let cursor = value.chars().count();
        Self { value, cursor }
    }

    /// The current text.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Consume the editor and return the text.
    pub fn into_value(self) -> String {
        self.value
    }

    /// Number of characters (not bytes).
    pub fn char_len(&self) -> usize {
        self.value.chars().count()
    }

    /// Cursor position in characters.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// True when there is no text.
    pub fn is_empty(&self) -> bool {
        self.value.is_empty()
    }

    /// Replace all content; the cursor moves to the end.
    pub fn set(&mut self, text: impl Into<String>) {
        self.value = text.into();
        self.cursor = self.value.chars().count();
    }

    /// Clear the editor.
    pub fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
    }

    /// Byte offset for the character cursor (for rendering or slicing).
    pub fn byte_offset(&self) -> usize {
        self.value
            .char_indices()
            .nth(self.cursor)
            .map(|(i, _)| i)
            .unwrap_or(self.value.len())
    }

    /// Insert a character at the cursor and advance it.
    pub fn insert(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        let at = self.byte_offset();
        self.value.insert(at, ch);
        self.cursor += 1;
    }

    /// Insert a string at the cursor.
    pub fn insert_str(&mut self, text: &str) {
        for ch in text.chars() {
            self.insert(ch);
        }
    }

    /// Delete the character before the cursor (Backspace).
    pub fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        let end = self.byte_offset();
        let start = self
            .value
            .char_indices()
            .nth(self.cursor - 1)
            .map(|(i, _)| i)
            .unwrap_or(0);
        self.value.replace_range(start..end, "");
        self.cursor -= 1;
        true
    }

    /// Delete the character under the cursor (Delete).
    pub fn delete(&mut self) -> bool {
        if self.cursor >= self.char_len() {
            return false;
        }
        let start = self.byte_offset();
        let end = self
            .value
            .char_indices()
            .nth(self.cursor + 1)
            .map(|(i, _)| i)
            .unwrap_or(self.value.len());
        self.value.replace_range(start..end, "");
        true
    }

    /// Delete from the cursor to the end of the line (Ctrl+K).
    pub fn kill_to_end(&mut self) -> bool {
        let at = self.byte_offset();
        if at >= self.value.len() {
            return false;
        }
        self.value.truncate(at);
        true
    }

    /// Delete from the start of the line to the cursor (Ctrl+U).
    pub fn kill_to_start(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        let at = self.byte_offset();
        self.value.replace_range(..at, "");
        self.cursor = 0;
        true
    }

    /// Move the cursor one character left.
    pub fn left(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.cursor -= 1;
        true
    }

    /// Move the cursor one character right.
    pub fn right(&mut self) -> bool {
        if self.cursor >= self.char_len() {
            return false;
        }
        self.cursor += 1;
        true
    }

    /// Move the cursor to the start of the line.
    pub fn home(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.cursor = 0;
        true
    }

    /// Move the cursor to the end of the line.
    pub fn end(&mut self) -> bool {
        let end = self.char_len();
        if self.cursor == end {
            return false;
        }
        self.cursor = end;
        true
    }

    pub fn delete_word_left(&mut self) {
        let end = self.byte_offset();
        if self.word_left() {
            self.value.replace_range(self.byte_offset()..end, "");
        }
    }

    /// Move the cursor one word left (Alt+Left / Ctrl+Left).
    pub fn word_left(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        let chars: Vec<char> = self.value.chars().collect();
        let mut i = self.cursor;
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        self.cursor = i;
        true
    }

    /// Move the cursor one word right (Alt+Right / Ctrl+Right).
    pub fn word_right(&mut self) -> bool {
        let chars: Vec<char> = self.value.chars().collect();
        if self.cursor >= chars.len() {
            return false;
        }
        let mut i = self.cursor;
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        self.cursor = i;
        true
    }

    /// Render the text with a visible caret marker (`▏`) after the cursor.
    pub fn rendered_with_cursor(&self) -> String {
        let mut out = String::new();
        for (i, ch) in self.value.chars().enumerate() {
            if i == self.cursor {
                out.push('▏');
            }
            out.push(ch);
        }
        if self.cursor >= self.char_len() {
            out.push('▏');
        }
        out
    }
}

/// A scroll offset that clamps values and supports page movements.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Scroll {
    offset: usize,
    len: usize,
    page: usize,
}

impl Scroll {
    /// Create a scroll state for `len` lines with a page size of `page`.
    pub fn new(page: usize) -> Self {
        Self {
            offset: 0,
            len: 0,
            page: page.max(1),
        }
    }

    /// Update total length and page size, clamping the offset.
    pub fn set_bounds(&mut self, len: usize, page: usize) {
        self.len = len;
        self.page = page.max(1);
        self.clamp();
    }

    pub fn page(&self) -> usize {
        self.page
    }

    pub fn set_tail(&mut self, len: usize, page: usize) {
        let follow = self.at_bottom();
        self.set_bounds(len, page);
        if follow {
            self.bottom();
        }
    }

    /// Current offset.
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// Total number of lines.
    pub fn len(&self) -> usize {
        self.len
    }

    /// True when there are no lines.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Largest valid offset so the last line stays visible.
    pub fn max_offset(&self) -> usize {
        self.len.saturating_sub(self.page)
    }

    /// Clamp the offset into the valid range.
    pub fn clamp(&mut self) {
        self.offset = self.offset.min(self.max_offset());
    }

    /// Scroll up by one line.
    pub fn up(&mut self) {
        self.offset = self.offset.saturating_sub(1);
    }

    /// Scroll down by one line.
    pub fn down(&mut self) {
        if self.offset < self.max_offset() {
            self.offset += 1;
        }
    }

    /// Scroll up by a page.
    pub fn page_up(&mut self) {
        self.offset = self.offset.saturating_sub(self.page);
    }

    /// Scroll down by a page.
    pub fn page_down(&mut self) {
        self.offset = (self.offset + self.page).min(self.max_offset());
    }

    /// Jump to the top.
    pub fn top(&mut self) {
        self.offset = 0;
    }

    /// Jump to the bottom.
    pub fn bottom(&mut self) {
        self.offset = self.max_offset();
    }

    /// True when the view is pinned to the newest lines.
    pub fn at_bottom(&self) -> bool {
        self.offset >= self.max_offset()
    }

    /// Follow new output: move to the bottom.
    pub fn follow(&mut self) {
        self.offset = self.max_offset();
    }

    /// Percentage scrolled (0..=100) for the status bar.
    pub fn percent(&self) -> usize {
        if self.max_offset() == 0 {
            100
        } else {
            self.offset * 100 / self.max_offset()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_and_backspace_roundtrip() {
        let mut input = InputLine::new();
        input.insert_str("hello");
        assert_eq!(input.value(), "hello");
        assert_eq!(input.cursor(), 5);
        assert!(input.backspace());
        assert_eq!(input.value(), "hell");
        input.insert('o');
        assert_eq!(input.value(), "hello");
    }

    #[test]
    fn cursor_movement_and_middle_insert() {
        let mut input = InputLine::with_text("hllo");
        input.home();
        input.right();
        input.insert('e');
        assert_eq!(input.value(), "hello");
        assert_eq!(input.cursor(), 2);
        input.end();
        input.left();
        input.insert('!');
        assert_eq!(input.value(), "hell!o");
        assert_eq!(input.cursor(), 5);
    }

    #[test]
    fn delete_and_kill_operations() {
        let mut input = InputLine::with_text("abcdef");
        input.home();
        input.right();
        input.right();
        assert!(input.delete());
        assert_eq!(input.value(), "abdef");
        assert!(input.kill_to_end());
        assert_eq!(input.value(), "ab");
        assert_eq!(input.cursor(), 2);
        assert!(!input.kill_to_end());
        input.set("xyz");
        input.left();
        assert!(input.kill_to_start());
        assert_eq!(input.value(), "z");
        assert_eq!(input.cursor(), 0);
    }

    #[test]
    fn word_navigation() {
        let mut input = InputLine::with_text("hayate tui monitor");
        input.word_left();
        assert_eq!(input.cursor(), 11);
        input.word_left();
        assert_eq!(input.cursor(), 7);
        input.word_right();
        assert_eq!(input.cursor(), 10);
        input.home();
        assert!(!input.word_left());
        input.end();
        assert!(!input.word_right());
    }

    #[test]
    fn unicode_is_edited_by_character() {
        let mut input = InputLine::with_text("Привет");
        assert_eq!(input.char_len(), 6);
        input.left();
        input.backspace();
        assert_eq!(input.value(), "Привт");
        assert_eq!(input.cursor(), 4);
        input.insert('е');
        assert_eq!(input.value(), "Привет");
        input.delete();
        assert!(!input.delete());
    }

    #[test]
    fn control_characters_are_ignored() {
        let mut input = InputLine::new();
        input.insert('a');
        input.insert('\n');
        input.insert('\t');
        assert_eq!(input.value(), "a");
    }

    #[test]
    fn rendered_cursor_marks_position() {
        let mut input = InputLine::with_text("ab");
        input.home();
        assert_eq!(input.rendered_with_cursor(), "▏ab");
        input.end();
        assert_eq!(input.rendered_with_cursor(), "ab▏");
        let empty = InputLine::new();
        assert_eq!(empty.rendered_with_cursor(), "▏");
    }

    #[test]
    fn byte_offset_handles_multibyte() {
        let mut input = InputLine::with_text("яя");
        input.home();
        assert_eq!(input.byte_offset(), 0);
        input.right();
        assert_eq!(input.byte_offset(), 2);
        input.end();
        assert_eq!(input.byte_offset(), 4);
    }

    #[test]
    fn scroll_clamps_and_pages() {
        let mut scroll = Scroll::new(3);
        scroll.set_bounds(10, 3);
        assert_eq!(scroll.max_offset(), 7);
        scroll.down();
        assert_eq!(scroll.offset(), 1);
        scroll.page_down();
        assert_eq!(scroll.offset(), 4);
        scroll.page_down();
        assert_eq!(scroll.offset(), 7);
        assert!(scroll.at_bottom());
        assert_eq!(scroll.percent(), 100);
        scroll.page_up();
        assert_eq!(scroll.offset(), 4);
        scroll.top();
        assert!(!scroll.at_bottom());
        assert_eq!(scroll.offset(), 0);
        scroll.bottom();
        assert_eq!(scroll.offset(), 7);
    }

    #[test]
    fn scroll_handles_short_content() {
        let mut scroll = Scroll::new(5);
        scroll.set_bounds(2, 5);
        assert_eq!(scroll.max_offset(), 0);
        scroll.down();
        scroll.page_down();
        assert_eq!(scroll.offset(), 0);
        assert_eq!(scroll.percent(), 100);
        scroll.set_bounds(0, 5);
        assert!(scroll.is_empty());
    }
}
