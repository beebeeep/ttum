use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    text::Line,
    widgets::Widget,
};
use ratatui_textarea::TextArea;

use crate::color_scheme::COLOR_SCHEME;

pub(crate) struct LabeledEdit<'a, 'b> {
    label: &'static str,
    edit: &'b TextArea<'a>,
}

impl<'a> LabeledEdit<'a, '_> {
    pub(crate) fn new(label: &'static str, edit: &'a TextArea) -> Self {
        Self { label, edit }
    }
}

impl Widget for &LabeledEdit<'_, '_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let layout = Layout::horizontal(vec![
            Constraint::Length(self.label.len() as u16),
            Constraint::Fill(1),
        ])
        .spacing(2)
        .split(area);
        Line::from(self.label.to_string())
            .style(COLOR_SCHEME.text_style().bold())
            .render(layout[0], buf);
        self.edit.render(layout[1], buf);
    }
}
