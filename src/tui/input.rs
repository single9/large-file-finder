//! Single-line text input and path completion.

use std::path::{Component, MAIN_SEPARATOR, Path, PathBuf, is_separator};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Default)]
pub struct TextInput {
    text: String,
    /// Byte offset, always on a character boundary.
    cursor: usize,
}

impl TextInput {
    pub fn set(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.text.len();
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Text before and after the cursor.
    pub fn split(&self) -> (&str, &str) {
        self.text.split_at(self.cursor)
    }

    fn previous(&self) -> usize {
        let before = self.split().0;
        before.char_indices().next_back().map_or(0, |(i, _)| i)
    }

    fn next(&self) -> usize {
        let after = self.split().1;
        self.cursor + after.chars().next().map_or(0, char::len_utf8)
    }

    /// Deletes back to the start of the word, or of the path component.
    fn delete_word(&mut self) {
        let stop = |c: char| c.is_whitespace() || is_separator(c);
        let before = self.split().0;
        let word_end = before.trim_end_matches(stop);
        let start = word_end
            .char_indices()
            .rev()
            .find(|(_, c)| stop(*c))
            .map_or(0, |(i, c)| i + c.len_utf8());
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    /// Returns whether the text changed.
    pub fn handle(&mut self, key: KeyEvent) -> bool {
        let before = self.text.len();
        // AltGr arrives as Ctrl+Alt on Windows and types ordinary characters.
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Left => self.cursor = self.previous(),
            KeyCode::Right => self.cursor = self.next(),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = self.text.len(),
            KeyCode::Char('w') if ctrl => self.delete_word(),
            KeyCode::Char('u') if ctrl => {
                self.text.replace_range(..self.cursor, "");
                self.cursor = 0;
            }
            KeyCode::Backspace => {
                let start = self.previous();
                self.text.replace_range(start..self.cursor, "");
                self.cursor = start;
            }
            KeyCode::Delete => {
                let end = self.next();
                self.text.replace_range(self.cursor..end, "");
            }
            KeyCode::Char(c) if !ctrl => {
                self.text.insert(self.cursor, c);
                self.cursor += c.len_utf8();
            }
            _ => {}
        }
        self.text.len() != before
    }
}

/// Resolves typed text to a path: expands a leading `~` and makes relative
/// input relative to `base`.
pub fn resolve(text: &str, base: &Path, home: Option<&Path>) -> PathBuf {
    let path = Path::new(text);
    let mut parts = path.components();
    if parts.next() == Some(Component::Normal("~".as_ref()))
        && let Some(home) = home
    {
        return home.join(parts.as_path());
    }
    base.join(path)
}

/// Completes the last component of `text` to a directory. Returns the new text
/// and, if it is still ambiguous, the names to choose from.
pub fn complete(text: &str, base: &Path, home: Option<&Path>) -> (String, Vec<String>) {
    if text == "~" {
        return (format!("~{MAIN_SEPARATOR}"), Vec::new());
    }
    let split = text.rfind(is_separator).map_or(0, |i| i + 1);
    let (parent, prefix) = text.split_at(split);
    let dir = resolve(parent, base, home);

    let fold = |s: &str| {
        if cfg!(any(windows, target_os = "macos")) {
            s.to_lowercase()
        } else {
            s.to_string()
        }
    };
    let wanted = fold(prefix);
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| fold(n).starts_with(&wanted))
        // Hidden directories only when asked for.
        .filter(|n| prefix.starts_with('.') || !n.starts_with('.'))
        .collect();
    names.sort();

    match names.as_slice() {
        [] => (text.to_string(), names),
        [only] => (format!("{parent}{only}{MAIN_SEPARATOR}"), Vec::new()),
        [first, rest @ ..] => {
            let mut common = first.as_str();
            for name in rest {
                let len = common
                    .char_indices()
                    .zip(name.chars())
                    .find(|((_, a), b)| a != b)
                    .map_or(common.len().min(name.len()), |((i, _), _)| i);
                common = &common[..len];
            }
            let completed = if common.len() > prefix.len() {
                common
            } else {
                prefix
            };
            (format!("{parent}{completed}"), names)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::testutil::TempDir;

    fn press(input: &mut TextInput, code: KeyCode) {
        input.handle(KeyEvent::new(code, KeyModifiers::NONE));
    }

    #[test]
    fn edits_multibyte_text_at_the_cursor() {
        let mut i = TextInput::default();
        i.set("a中é");
        press(&mut i, KeyCode::Left);
        press(&mut i, KeyCode::Backspace);
        assert_eq!(i.split(), ("a", "é"));
        press(&mut i, KeyCode::Char('文'));
        press(&mut i, KeyCode::Delete);
        press(&mut i, KeyCode::Delete);
        assert_eq!(i.split(), ("a文", ""));
        press(&mut i, KeyCode::Home);
        press(&mut i, KeyCode::Backspace);
        press(&mut i, KeyCode::Char('x'));
        assert_eq!(i.text(), "xa文");
    }

    #[test]
    fn ctrl_w_deletes_one_path_component() {
        let mut i = TextInput::default();
        i.set("/home/me/專案/");
        let ctrl_w = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);
        i.handle(ctrl_w);
        assert_eq!(i.text(), "/home/me/");
        i.handle(ctrl_w);
        i.handle(ctrl_w);
        i.handle(ctrl_w);
        assert_eq!(i.text(), "");
    }

    #[test]
    fn expands_a_leading_tilde_only() {
        let (base, home) = (Path::new("/base"), Some(Path::new("/h/me")));
        assert_eq!(resolve("~", base, home), Path::new("/h/me"));
        assert_eq!(resolve("~/x/y", base, home), Path::new("/h/me/x/y"));
        assert_eq!(resolve("x/~", base, home), Path::new("/base/x/~"));
        assert_eq!(resolve("~other", base, home), Path::new("/base/~other"));
    }

    #[test]
    fn completes_directories() {
        let tmp = TempDir::new("complete");
        tmp.file("project-one/x", 1);
        tmp.file("project-two/x", 1);
        tmp.file("project-file", 1);
        tmp.file("other/x", 1);
        let sep = MAIN_SEPARATOR;
        let run = |text: &str| complete(text, tmp.path(), Some(tmp.path()));
        assert_eq!(run("o"), (format!("other{sep}"), vec![]));
        let (text, names) = run(&format!("~{sep}pr"));
        assert_eq!(text, format!("~{sep}project-"));
        assert_eq!(names, ["project-one", "project-two"]);
        assert_eq!(run("nope"), ("nope".to_string(), vec![]));
    }
}
