//! The one place that decides colours. Mid-tone 256-colour indices are used so
//! text stays readable on both dark and light terminal backgrounds; with
//! `NO_COLOR` set, only modifiers (bold, dim, reversed) are used.

use ratatui::style::{Color, Modifier, Style};

const ACCENT: Color = Color::Indexed(33);
const DIR: Color = Color::Indexed(37);
const MUTED: Color = Color::Indexed(244);
const OK: Color = Color::Indexed(71);
const WARN: Color = Color::Indexed(172);
const DANGER: Color = Color::Indexed(167);
const LOCKED: Color = Color::Indexed(133);
const CURSOR_BG: Color = Color::Indexed(24);
const CURSOR_FG: Color = Color::Indexed(231);

const MB: u64 = 1_000_000;
const GB: u64 = 1_000 * MB;

pub struct Theme {
    color: bool,
}

impl Theme {
    pub fn from_env() -> Self {
        let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        Self::new(!no_color)
    }

    pub fn new(color: bool) -> Self {
        Self { color }
    }

    fn fg(&self, color: Color) -> Style {
        if self.color {
            Style::new().fg(color)
        } else {
            Style::new()
        }
    }

    pub fn accent(&self) -> Style {
        self.fg(ACCENT)
    }

    pub fn title(&self) -> Style {
        self.accent().add_modifier(Modifier::BOLD)
    }

    pub fn border(&self) -> Style {
        self.fg(MUTED)
    }

    pub fn muted(&self) -> Style {
        self.fg(MUTED)
    }

    pub fn dir(&self) -> Style {
        self.fg(DIR).add_modifier(Modifier::BOLD)
    }

    pub fn ok(&self) -> Style {
        self.fg(OK)
    }

    pub fn warn(&self) -> Style {
        self.fg(WARN)
    }

    pub fn danger(&self) -> Style {
        self.fg(DANGER).add_modifier(Modifier::BOLD)
    }

    pub fn locked(&self) -> Style {
        self.fg(LOCKED)
    }

    pub fn cursor(&self) -> Style {
        if self.color {
            Style::new()
                .fg(CURSOR_FG)
                .bg(CURSOR_BG)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().add_modifier(Modifier::REVERSED)
        }
    }

    /// Applied to everything behind a modal overlay.
    pub fn backdrop(&self) -> Style {
        let style = if self.color {
            Style::new().fg(MUTED).bg(Color::Reset)
        } else {
            Style::new()
        };
        style
            .remove_modifier(Modifier::BOLD | Modifier::REVERSED)
            .add_modifier(Modifier::DIM)
    }

    /// Size colour by magnitude, so big items stand out at a glance.
    pub fn size(&self, bytes: u64) -> Style {
        match bytes {
            b if b >= 10 * GB => self.danger(),
            b if b >= GB => self.warn().add_modifier(Modifier::BOLD),
            b if b >= 100 * MB => self.accent(),
            b if b >= MB => Style::new(),
            _ => self.muted(),
        }
    }
}
