use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::{env, path::PathBuf};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Debug, Default)]
pub struct LineInput {
    pub text: String,
    pub cursor_chars: usize,
}

impl LineInput {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let cursor_chars = text.chars().count();
        Self { text, cursor_chars }
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor_chars = self.text.chars().count();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor_chars = 0;
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn insert_char(&mut self, ch: char) {
        let byte_idx = char_to_byte(&self.text, self.cursor_chars);
        self.text.insert(byte_idx, ch);
        self.cursor_chars += 1;
    }

    pub fn insert_str(&mut self, s: &str) {
        let cleaned: String = s.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
        if cleaned.is_empty() {
            return;
        }
        let byte_idx = char_to_byte(&self.text, self.cursor_chars);
        self.text.insert_str(byte_idx, &cleaned);
        self.cursor_chars += cleaned.chars().count();
    }

    pub fn backspace(&mut self) {
        if self.cursor_chars == 0 {
            return;
        }
        let end = char_to_byte(&self.text, self.cursor_chars);
        let start = char_to_byte(&self.text, self.cursor_chars - 1);
        self.text.replace_range(start..end, "");
        self.cursor_chars -= 1;
    }

    pub fn delete(&mut self) {
        let total = self.text.chars().count();
        if self.cursor_chars >= total {
            return;
        }
        let start = char_to_byte(&self.text, self.cursor_chars);
        let end = char_to_byte(&self.text, self.cursor_chars + 1);
        self.text.replace_range(start..end, "");
    }

    pub fn move_left(&mut self) {
        self.cursor_chars = self.cursor_chars.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let total = self.text.chars().count();
        if self.cursor_chars < total {
            self.cursor_chars += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor_chars = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor_chars = self.text.chars().count();
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press {
            return false;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('a') if ctrl => self.move_home(),
            KeyCode::Char('e') if ctrl => self.move_end(),
            KeyCode::Char('u') if ctrl => {
                let end = char_to_byte(&self.text, self.cursor_chars);
                self.text.replace_range(0..end, "");
                self.cursor_chars = 0;
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.insert_char(c);
            }
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.move_left(),
            KeyCode::Right => self.move_right(),
            KeyCode::Home => self.move_home(),
            KeyCode::End => self.move_end(),
            _ => return false,
        }
        true
    }

    pub fn visible_slice(&self, max_cols: u16) -> (String, u16) {
        let max_cols = usize::from(max_cols.max(1));
        let chars: Vec<(char, usize)> = self
            .text
            .chars()
            .map(|c| (c, UnicodeWidthChar::width(c).unwrap_or(0)))
            .collect();
        let cursor = self.cursor_chars.min(chars.len());
        let cursor_col: usize = chars[..cursor].iter().map(|(_, w)| *w).sum();

        let mut start_idx = 0usize;
        let mut start_col = 0usize;
        if cursor_col >= max_cols {
            let target_start_col = cursor_col - max_cols + 1;
            while start_idx < cursor && start_col < target_start_col {
                start_col += chars[start_idx].1;
                start_idx += 1;
            }
        }

        let mut visible = String::new();
        let mut used_cols = 0usize;
        for &(ch, w) in &chars[start_idx..] {
            if used_cols + w > max_cols {
                break;
            }
            visible.push(ch);
            used_cols += w;
        }
        let rel_cursor = cursor_col.saturating_sub(start_col).min(max_cols.saturating_sub(1));
        (visible, rel_cursor as u16)
    }
}

#[derive(Clone, Debug)]
pub struct MultilineEditor {
    pub lines: Vec<String>,
    pub row: usize,
    pub col_chars: usize,
    pub scroll_y: usize,
}

impl Default for MultilineEditor {
    fn default() -> Self {
        Self::new("")
    }
}

impl MultilineEditor {
    pub fn new(text: &str) -> Self {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut lines: Vec<String> = normalized.split('\n').map(str::to_owned).collect();
        if lines.is_empty() {
            lines.push(String::new());
        }
        let row = lines.len() - 1;
        let col_chars = lines[row].chars().count();
        Self {
            lines,
            row,
            col_chars,
            scroll_y: 0,
        }
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn move_cursor_to_start(&mut self) {
        self.row = 0;
        self.col_chars = 0;
        self.scroll_y = 0;
    }

    pub fn insert_char(&mut self, ch: char) {
        if ch == '\n' {
            self.newline();
            return;
        }
        let line = &mut self.lines[self.row];
        let byte_idx = char_to_byte(line, self.col_chars);
        line.insert(byte_idx, ch);
        self.col_chars += 1;
    }

    pub fn insert_str(&mut self, s: &str) {
        let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
        for ch in normalized.chars() {
            self.insert_char(ch);
        }
    }

    pub fn newline(&mut self) {
        let line = &mut self.lines[self.row];
        let byte_idx = char_to_byte(line, self.col_chars);
        let tail = line.split_off(byte_idx);
        self.row += 1;
        self.lines.insert(self.row, tail);
        self.col_chars = 0;
    }

    pub fn backspace(&mut self) {
        if self.col_chars > 0 {
            let line = &mut self.lines[self.row];
            let end = char_to_byte(line, self.col_chars);
            let start = char_to_byte(line, self.col_chars - 1);
            line.replace_range(start..end, "");
            self.col_chars -= 1;
        } else if self.row > 0 {
            let current = self.lines.remove(self.row);
            self.row -= 1;
            let prev = &mut self.lines[self.row];
            self.col_chars = prev.chars().count();
            prev.push_str(&current);
        }
    }

    pub fn delete(&mut self) {
        let len_chars = self.lines[self.row].chars().count();
        if self.col_chars < len_chars {
            let line = &mut self.lines[self.row];
            let start = char_to_byte(line, self.col_chars);
            let end = char_to_byte(line, self.col_chars + 1);
            line.replace_range(start..end, "");
        } else if self.row + 1 < self.lines.len() {
            let next = self.lines.remove(self.row + 1);
            self.lines[self.row].push_str(&next);
        }
    }

    pub fn move_left(&mut self) {
        if self.col_chars > 0 {
            self.col_chars -= 1;
        } else if self.row > 0 {
            self.row -= 1;
            self.col_chars = self.lines[self.row].chars().count();
        }
    }

    pub fn move_right(&mut self) {
        let len_chars = self.lines[self.row].chars().count();
        if self.col_chars < len_chars {
            self.col_chars += 1;
        } else if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col_chars = 0;
        }
    }

    pub fn move_up(&mut self) {
        if self.row > 0 {
            let display_col = self.current_display_col();
            self.row -= 1;
            self.col_chars = display_col_to_char(&self.lines[self.row], display_col);
        }
    }

    pub fn move_down(&mut self) {
        if self.row + 1 < self.lines.len() {
            let display_col = self.current_display_col();
            self.row += 1;
            self.col_chars = display_col_to_char(&self.lines[self.row], display_col);
        }
    }

    pub fn move_home(&mut self) {
        self.col_chars = 0;
    }

    pub fn move_end(&mut self) {
        self.col_chars = self.lines[self.row].chars().count();
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press {
            return false;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('a') if ctrl => self.move_home(),
            KeyCode::Char('e') if ctrl => self.move_end(),
            KeyCode::Char('k') if ctrl => {
                let line = &mut self.lines[self.row];
                let byte_idx = char_to_byte(line, self.col_chars);
                if byte_idx < line.len() {
                    line.truncate(byte_idx);
                } else if self.row + 1 < self.lines.len() {
                    let next = self.lines.remove(self.row + 1);
                    self.lines[self.row].push_str(&next);
                }
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.insert_char(c);
            }
            KeyCode::Enter => self.newline(),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.move_left(),
            KeyCode::Right => self.move_right(),
            KeyCode::Up => self.move_up(),
            KeyCode::Down => self.move_down(),
            KeyCode::Home => self.move_home(),
            KeyCode::End => self.move_end(),
            _ => return false,
        }
        true
    }

    fn current_display_col(&self) -> usize {
        let line = &self.lines[self.row];
        let byte_idx = char_to_byte(line, self.col_chars);
        UnicodeWidthStr::width(&line[..byte_idx])
    }

    pub fn render_lines_and_cursor(
        &mut self,
        area_width: u16,
        area_height: u16,
    ) -> (Vec<String>, u16, u16) {
        let width = usize::from(area_width.max(1));
        let height = usize::from(area_height.max(1));
        let mut visual_lines = Vec::new();
        let mut cursor_vx = 0usize;
        let mut cursor_vy = 0usize;

        for (line_idx, line) in self.lines.iter().enumerate() {
            let chunks = wrap_line_with_cursor(
                line,
                width,
                (line_idx == self.row).then_some(self.col_chars),
            );
            for (chunk_text, maybe_cursor_col) in chunks {
                if let Some(cx) = maybe_cursor_col {
                    cursor_vy = visual_lines.len();
                    cursor_vx = cx.min(width.saturating_sub(1));
                }
                visual_lines.push(chunk_text);
            }
        }
        if visual_lines.is_empty() {
            visual_lines.push(String::new());
        }

        if cursor_vy < self.scroll_y {
            self.scroll_y = cursor_vy;
        } else if cursor_vy >= self.scroll_y + height {
            self.scroll_y = cursor_vy + 1 - height;
        }
        let max_scroll = visual_lines.len().saturating_sub(height);
        self.scroll_y = self.scroll_y.min(max_scroll);

        let visible: Vec<String> = visual_lines
            .into_iter()
            .skip(self.scroll_y)
            .take(height)
            .collect();
        let rel_y = cursor_vy.saturating_sub(self.scroll_y) as u16;
        (visible, cursor_vx as u16, rel_y)
    }
}

fn wrap_line_with_cursor(
    line: &str,
    max_width: usize,
    cursor_char: Option<usize>,
) -> Vec<(String, Option<usize>)> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    let mut found_cursor = None;

    for (char_idx, ch) in line.chars().enumerate() {
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if current_width > 0 && current_width + ch_width > max_width {
            chunks.push((std::mem::take(&mut current), found_cursor.take()));
            current_width = 0;
        }
        if cursor_char == Some(char_idx) {
            found_cursor = Some(current_width);
        }
        current.push(ch);
        current_width += ch_width;
    }

    if cursor_char == Some(line.chars().count()) {
        if current_width >= max_width {
            chunks.push((std::mem::take(&mut current), found_cursor.take()));
            chunks.push((String::new(), Some(0)));
            return chunks;
        }
        found_cursor = Some(current_width);
    }

    chunks.push((current, found_cursor));
    chunks
}

pub fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map_or(s.len(), |(byte_idx, _)| byte_idx)
}

fn display_col_to_char(s: &str, target_col: usize) -> usize {
    let mut col = 0usize;
    for (idx, ch) in s.chars().enumerate() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if col + w > target_col {
            return idx;
        }
        col += w;
    }
    s.chars().count()
}

pub fn normalize_input_path(raw: &str) -> PathBuf {
    let mut s = raw.trim().to_owned();
    if (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
        || (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
    {
        s = s[1..s.len() - 1].to_owned();
    } else if s.contains('\\') {
        let mut unescaped = String::with_capacity(s.len());
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(next) = chars.next() {
                    unescaped.push(next);
                }
            } else {
                unescaped.push(c);
            }
        }
        s = unescaped;
    }
    if s == "~" {
        if let Some(home) = env::var_os("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_korean_line_input_cursor_and_width() {
        let mut input = LineInput::new("안녕");
        input.move_left();
        input.insert_char('!');
        assert_eq!(input.as_str(), "안!녕");
        assert_eq!(input.cursor_chars, 2);

        let (slice, col) = input.visible_slice(10);
        assert_eq!(slice, "안!녕");
        assert_eq!(col, 3); // "안"(2) + "!"(1)

        input.backspace();
        assert_eq!(input.as_str(), "안녕");
        let (_, col_after) = input.visible_slice(3);
        assert_eq!(col_after, 2);
    }

    #[test]
    fn wraps_korean_multiline_editor_without_byte_panics() {
        let mut editor = MultilineEditor::new("가나다라마바");
        let (lines, cx, cy) = editor.render_lines_and_cursor(6, 4);
        assert_eq!(lines, vec!["가나다", "라마바", ""]);
        assert_eq!((cx, cy), (0, 2));

        editor.move_left();
        editor.insert_char('!');
        assert_eq!(editor.text(), "가나다라마!바");
    }

    #[test]
    fn normalizes_drag_and_drop_paths() {
        assert_eq!(
            normalize_input_path(r"  /Users/kim/Downloads/회의\ 녹음\ (1).m4a  "),
            PathBuf::from("/Users/kim/Downloads/회의 녹음 (1).m4a")
        );
        assert_eq!(
            normalize_input_path("'/tmp/my meeting.wav'"),
            PathBuf::from("/tmp/my meeting.wav")
        );
    }
}
