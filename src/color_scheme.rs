use std::sync::LazyLock;

use ratatui::style::{Color, Style};

pub(crate) static COLOR_SCHEME: LazyLock<ColorScheme, fn() -> ColorScheme> =
    LazyLock::new(ColorScheme::load);

pub(crate) struct ColorScheme {
    pub(crate) text_fg: Color,
    pub(crate) text_bg: Color,
    pub(crate) err_text_fg: Color,
    pub(crate) err_text_bg: Color,
    pub(crate) cursor_fg: Color,
    pub(crate) cursor_bg: Color,
    pub(crate) progress_fg: Color,
    pub(crate) progress_bg: Color,
    pub(crate) status_bar_bg: Color,
    pub(crate) status_bar_fg: Color,
}

impl ColorScheme {
    fn load() -> Self {
        Self {
            text_fg: Color::Reset,
            text_bg: Color::Reset,
            err_text_fg: Color::Rgb(0xd0, 0xd0, 0xd0),
            err_text_bg: Color::Red,
            cursor_fg: Color::Rgb(0, 0, 0),
            cursor_bg: Color::Rgb(0xbf, 0xdb, 0xfe),
            progress_bg: Color::Rgb(0xbf, 0xdb, 0xfe),
            progress_fg: Color::Rgb(0, 0, 0),
            status_bar_fg: Color::Rgb(0, 0, 0),
            status_bar_bg: Color::Rgb(0xd0, 0xd0, 0xd0),
        }
    }
    pub(crate) fn text_style(&self) -> Style {
        Style::default().bg(self.text_bg).fg(self.text_fg)
    }
    pub(crate) fn err_text_style(&self) -> Style {
        Style::default().bg(self.err_text_bg).fg(self.err_text_fg)
    }
}
