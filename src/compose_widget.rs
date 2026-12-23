use anyhow::{Context, Result, anyhow};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::Line,
    widgets::{Block, BorderType, Clear, Widget},
};
use ratatui_textarea::TextArea;
use time::{OffsetDateTime, UtcOffset};
use tracing::debug;

use crate::{
    color_scheme::COLOR_SCHEME,
    mail::{self, Address},
    model::Message,
    util::centered_rect,
    widgets::LabeledEdit,
};
const FLD_ADDR_TO: usize = 0;
const FLD_ADDR_CC: usize = 1;
const FLD_ADDR_BCC: usize = 2;
const FLD_SUBJECT: usize = 3;
const FLD_MESSAGE: usize = 4;

pub(crate) struct ComposeView<'a> {
    account: Box<str>,
    email: Box<str>,
    text_areas: Vec<TextArea<'a>>,
    active_text_area: usize,
    reply_to: Option<Box<str>>,
}

impl<'a> ComposeView<'a> {
    pub(crate) fn new_mail(account: Box<str>, email: Box<str>) -> Self {
        let mut s = Self {
            account,
            email,
            text_areas: vec![
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
            ],
            active_text_area: 0,
            reply_to: None,
        };
        s.on_focus_change();
        for ta in &mut s.text_areas {
            ta.set_style(COLOR_SCHEME.text_style());
            ta.set_cursor_line_style(Style::default());
        }
        let msg_block = Block::bordered().border_type(BorderType::Rounded);
        s.text_areas[FLD_MESSAGE].set_block(msg_block);
        s
    }

    pub(crate) fn new_reply(
        account: Box<str>,
        email: Box<str>,
        msg: &mail::Email,
        reply_all: bool,
    ) -> Self {
        let mut s = Self::new_mail(account, email);
        s.text_areas[FLD_SUBJECT].insert_str(format!("Re: {}", msg.envelope.subject));
        s.reply_to = if let Some(id) = &msg.envelope.message_id {
            Some(id.clone())
        } else {
            None
        };
        if let Some(addr) = &msg.envelope.from {
            s.text_areas[FLD_ADDR_TO].insert_str(addr.to_string());
        }
        if reply_all {
            s.text_areas[FLD_ADDR_CC].insert_str(
                msg.envelope
                    .cc
                    .iter()
                    .map(String::from)
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
        let ts = msg.envelope.get_ts();
        let local_offset = UtcOffset::local_offset_at(*ts).unwrap_or(UtcOffset::UTC);
        if let Some(body) = &msg.body {
            let attribution = format!(
                "On {}, {} wrote:\n",
                ts.to_offset(local_offset),
                msg.envelope
                    .from
                    .as_ref()
                    .map_or(String::from("undisclosed sender"), |v| v.to_string())
            );
            s.text_areas[FLD_MESSAGE].insert_str("\n\n");
            s.text_areas[FLD_MESSAGE].insert_str(attribution);
            for line in body.lines() {
                s.text_areas[FLD_MESSAGE].insert_str("> ");
                s.text_areas[FLD_MESSAGE].insert_str(line);
                s.text_areas[FLD_MESSAGE].insert_str("\n");
            }
            s.text_areas[FLD_MESSAGE].move_cursor(ratatui_textarea::CursorMove::Top);
            s.text_areas[FLD_MESSAGE].move_cursor(ratatui_textarea::CursorMove::Head);
        }
        // TODO: quoting, attribution lines
        s.active_text_area = FLD_MESSAGE;
        s.on_focus_change();
        s
    }
    pub(crate) fn key_input(&mut self, k: KeyEvent) -> Option<Message> {
        if k.code == KeyCode::Enter && self.active_text_area != FLD_MESSAGE {
            return Some(Message::FocusNext);
        }
        self.text_areas[self.active_text_area].input(k);
        None
    }

    pub(crate) fn focus_prev(&mut self) -> Option<Message> {
        self.active_text_area =
            (self.active_text_area + self.text_areas.len() - 1) % self.text_areas.len();
        self.on_focus_change();
        None
    }

    pub(crate) fn focus_next(&mut self) -> Option<Message> {
        self.active_text_area = (self.active_text_area + 1) % self.text_areas.len();
        self.on_focus_change();
        None
    }

    pub(crate) fn get_composed_email(&self) -> Result<(Box<str>, lettre::Message)> {
        let mut builder = lettre::Message::builder()
            .from(self.email.parse()?)
            .subject(
                self.text_areas[FLD_SUBJECT]
                    .lines()
                    .first()
                    .unwrap_or(&String::from("")),
            )
            .user_agent(format!("{}-{}", crate::APP, crate::VERSION))
            .header(lettre::message::header::ContentType::TEXT_PLAIN);

        if let Some(id) = &self.reply_to {
            builder = builder.in_reply_to(id.to_string());
        }

        let addrs_to = self.text_areas[FLD_ADDR_TO]
            .lines()
            .first()
            .context("missing recepient")?;
        let mut recipients = 0;
        for addr in addrs_to.split(",") {
            let addr = addr.trim();
            if addr.is_empty() {
                continue;
            }
            recipients += 1;
            builder = builder.to(addr.parse().context("parsing recipient")?);
        }
        if recipients < 1 {
            return Err(anyhow!("Must include at least one recipient"));
        }

        if let Some(addrs_cc) = self.text_areas[FLD_ADDR_CC].lines().first() {
            for addr in addrs_cc.split(",") {
                let addr = addr.trim();
                if addr.is_empty() {
                    continue;
                }
                debug!("cc {addr}");
                builder = builder.cc(addr.parse().context("parsing CC")?);
            }
        }

        if let Some(addrs_bcc) = self.text_areas[FLD_ADDR_BCC].lines().first() {
            for addr in addrs_bcc.split(",") {
                let addr = addr.trim();
                if addr.is_empty() {
                    continue;
                }
                debug!("cc {addr}");
                builder = builder.bcc(addr.parse().context("parsing BCC")?);
            }
        }

        let body = self.text_areas[FLD_MESSAGE].lines().join("\n");
        let message = builder.body(body).context("building message")?;
        Ok((self.account.clone(), message))
    }

    fn on_focus_change(&mut self) {
        for (i, tv) in self.text_areas.iter_mut().enumerate() {
            if i == self.active_text_area {
                tv.set_cursor_style(Style::default().add_modifier(Modifier::REVERSED));
            } else {
                tv.set_cursor_style(Style::default());
            }
        }
    }
}

impl Widget for &ComposeView<'_> {
    fn render(self, area: ratatui::prelude::Rect, buf: &mut ratatui::prelude::Buffer)
    where
        Self: Sized,
    {
        let window_area = centered_rect(area, 70, 70, 20, 60);
        let block = Block::bordered()
            .title(" New email ")
            .title_bottom(
                Line::from(
                    " Press Ctrl+S or Alt+Enter to send, double Esc to close without saving ",
                )
                .centered(),
            )
            .border_type(BorderType::Double);
        block.inner(window_area);
        let layout = Layout::vertical(vec![
            Constraint::Max(1),
            Constraint::Max(1),
            Constraint::Fill(1),
        ])
        .spacing(0)
        .horizontal_margin(1)
        .split(block.inner(window_area));
        let addrs_layout = Layout::horizontal(vec![
            Constraint::Percentage(50),
            Constraint::Fill(1),
            Constraint::Fill(1),
        ])
        .spacing(1)
        .split(layout[0]);

        Clear.render(window_area, buf);
        block.render(window_area, buf);
        LabeledEdit::new("To: ", &self.text_areas[FLD_ADDR_TO]).render(addrs_layout[0], buf);
        LabeledEdit::new("Cc: ", &self.text_areas[FLD_ADDR_CC]).render(addrs_layout[1], buf);
        LabeledEdit::new("Bcc: ", &self.text_areas[FLD_ADDR_BCC]).render(addrs_layout[2], buf);
        LabeledEdit::new("Subject: ", &self.text_areas[FLD_SUBJECT]).render(layout[1], buf);
        self.text_areas[FLD_MESSAGE].render(layout[2], buf);
    }
}
