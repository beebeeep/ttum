use ratatui::{
    layout::{Constraint, Layout},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Paragraph, Widget, Wrap},
};

use crate::{
    color_scheme::COLOR_SCHEME,
    mail::Email,
    model::{Message, ScrollDirection},
};

pub(crate) struct Content {
    pub(crate) focused: bool,
    pub(crate) email: Option<Email>,
    scroll: (u16, u16),
}

impl Content {
    pub(crate) fn new() -> Self {
        Self {
            focused: false,
            email: None,
            scroll: (0, 0),
        }
    }

    pub(crate) fn scroll(&mut self, d: ScrollDirection) -> Option<Message> {
        match d {
            ScrollDirection::Up => {
                self.scroll.0 = self.scroll.0.saturating_sub(1);
            }
            ScrollDirection::Down => self.scroll.0 += 1,
            ScrollDirection::Right => self.scroll.1 = self.scroll.1.saturating_sub(1),
            ScrollDirection::Left => self.scroll.1 += 1,
        }
        None
    }
}

impl Widget for &mut Content {
    fn render(self, area: ratatui::prelude::Rect, buf: &mut ratatui::prelude::Buffer)
    where
        Self: Sized,
    {
        let default_style = COLOR_SCHEME.text_style();
        let highlight_style = Style::default()
            .fg(COLOR_SCHEME.cursor_fg)
            .bg(COLOR_SCHEME.cursor_bg);

        let block = Block::bordered()
            .title(" Message ")
            .title_style(if self.focused {
                highlight_style.bold()
            } else {
                default_style
            })
            .title_alignment(ratatui::layout::Alignment::Left)
            .border_type(ratatui::widgets::BorderType::Rounded)
            .border_style(default_style);

        let content_area = block.inner(area);
        block.render(area, buf);

        if let Some(email) = self.email.as_ref() {
            let body = email.body.as_ref().map(AsRef::as_ref).unwrap_or("");
            let mut headers = Vec::new();
            let mut constraints = Vec::new();
            if let Some(addr) = &email.envelope.from {
                headers.push(Line::from(vec![
                    Span::styled("From: ", COLOR_SCHEME.text_style().bold()),
                    Span::styled(addr.to_string(), COLOR_SCHEME.text_style()),
                ]));
                constraints.push(Constraint::Length(1));
            }
            if !email.envelope.to.is_empty() {
                headers.push(Line::from(vec![
                    Span::styled("To: ", COLOR_SCHEME.text_style().bold()),
                    Span::styled(
                        email
                            .envelope
                            .to
                            .iter()
                            .map(String::from)
                            .collect::<Vec<_>>()
                            .join(", "),
                        COLOR_SCHEME.text_fg,
                    ),
                ]));
                constraints.push(Constraint::Length(1));
            }
            if !email.envelope.cc.is_empty() {
                headers.push(Line::from(vec![
                    Span::styled("Cc: ", COLOR_SCHEME.text_style().bold()),
                    Span::styled(
                        email
                            .envelope
                            .cc
                            .iter()
                            .map(String::from)
                            .collect::<Vec<_>>()
                            .join(", "),
                        COLOR_SCHEME.text_fg,
                    ),
                ]));
                constraints.push(Constraint::Length(1));
            }
            if !email.envelope.bcc.is_empty() {
                headers.push(Line::from(vec![
                    Span::styled("Bcc: ", COLOR_SCHEME.text_style().bold()),
                    Span::styled(
                        email
                            .envelope
                            .bcc
                            .iter()
                            .map(String::from)
                            .collect::<Vec<_>>()
                            .join(", "),
                        COLOR_SCHEME.text_fg,
                    ),
                ]));
                constraints.push(Constraint::Length(1));
            }
            headers.push(Line::from(vec![
                Span::styled("Subject: ", COLOR_SCHEME.text_style().bold()),
                Span::styled(email.envelope.subject.to_string(), COLOR_SCHEME.text_fg),
            ]));
            constraints.push(Constraint::Length(1)); // subject
            constraints.push(Constraint::Length(1)); // gap between headers and content
            constraints.push(Constraint::Fill(1)); // content

            let layout = Layout::vertical(constraints).split(content_area);
            for (i, header) in headers.into_iter().enumerate() {
                header.render(layout[i], buf);
            }
            let paragraph = Paragraph::new(body)
                .style(default_style)
                .wrap(Wrap { trim: true })
                .scroll(self.scroll);
            paragraph.render(*layout.last().unwrap(), buf);
        }
    }
}
