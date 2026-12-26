use std::{
    collections::VecDeque,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use crate::{
    color_scheme::COLOR_SCHEME,
    compose_widget::ComposeView,
    content_widget::Content,
    emails_widget::EmailsList,
    imap::{self},
    mail::{Account, Email, Envelope, Mailbox, MailboxWithMetadata},
    mailboxes_widget::MailboxesList,
    model::{
        ActivePane, ComposeMode, EmailSelector, LastPressedKey, Message, Model, ReindexStatus,
        RunningState, ScrollDirection,
    },
    util::centered_rect,
};
use anyhow::{Context, Result, anyhow};
use crossterm::event::KeyModifiers;
use lettre::Transport;
use ratatui::{
    Frame,
    crossterm::event::{self, Event, KeyCode},
    layout::{Constraint, Layout, Margin, Rect},
    style::Style,
    widgets::{Block, Clear, LineGauge, Paragraph, TableState, Wrap},
};
use tracing::{debug, error};

pub struct App<'a> {
    model: Model<'a>,

    db: rusqlite::Connection,
    events_rx: mpsc::Receiver<Message>,
    events_tx: mpsc::Sender<Message>,
}

impl<'a> App<'a> {
    pub fn load(mut db: rusqlite::Connection, update: bool) -> Result<Self> {
        let mailboxes =
            MailboxWithMetadata::load_all(update, &mut db).context("loading mailboxes")?;

        let (events_tx, events_rx) = mpsc::channel();
        let r = Self {
            model: Model {
                error_message: None,
                prev_running_state: None,
                accounts: Account::load_all(&db)?,
                running_state: RunningState::MainView,
                active_pane: ActivePane::Mailboxes,
                status_bar_text: String::new(),
                status_bar_ts: Instant::now(),
                mbox_pane: MailboxesList::new(
                    &(mailboxes
                        .iter()
                        .map(|v| v.inner.clone())
                        .collect::<Vec<Mailbox>>()),
                ),
                emails_pane: EmailsList {
                    emails: VecDeque::new(),
                    selected_email: 0,
                    table_state: TableState::default(),
                    focused: false,
                },
                content_pane: Content::new(),
                compose_window: None,
                reindex_status: ReindexStatus::default(),
                last_key: LastPressedKey::default(),
            },
            db,
            events_rx,
            events_tx,
        };

        Ok(r)
    }

    pub fn run(mut self) -> Result<()> {
        let mut terminal = ratatui::try_init()?;

        let key_events = self.events_tx.clone();
        thread::spawn(move || Self::event_poller(key_events));

        self.start_mailbox_updaters()
            .context("starting background mailbox updaters")?;
        self.start_inbox_watchers()
            .context("starting background inbox watchers")?;

        // ticker for refreshing UI and various housekeeping
        let events = self.events_tx.clone();
        thread::spawn(move || {
            let _ = events.send(Message::Scroll(ScrollDirection::Down)); // this will select first mailbox of first account, thus initializing the view
            let _ = events.send(Message::FocusNext); // focus on list of messages
            loop {
                thread::sleep(Duration::from_millis(500));
                let _ = events.send(Message::Noop);
            }
        });

        terminal.draw(|f| self.view(f))?;
        while self.model.running_state != RunningState::Done {
            let mut current_msg = Some(self.events_rx.recv().context("event channel died")?);

            while let Some(msg) = current_msg.take() {
                current_msg = match self.update(msg) {
                    Ok(msg) => msg,
                    Err(e) => Some(Message::Error(format!("{e:#}").into_boxed_str())),
                };
            }
            // Render the current view
            terminal.draw(|f| self.view(f))?;
        }
        Ok(())
    }

    fn view(&mut self, frame: &mut Frame) {
        self.render(self.model.running_state.clone(), frame);
    }

    fn render(&mut self, state: RunningState, frame: &mut Frame) {
        let layout =
            Layout::vertical([Constraint::Fill(1), Constraint::Max(1)]).split(frame.area());
        self.status_bar(frame, layout[1]);
        match state {
            RunningState::MainView => self.main_view(frame, layout[0]),
            RunningState::Done => {}
            RunningState::ComposeMail => self.compose_view(frame, layout[0]),
            RunningState::Reindex => self.reindex_view(frame, layout[0]),
            RunningState::Error => self.error_view(frame, layout[0]),
        }
    }

    fn status_bar(&self, frame: &mut Frame, area: Rect) {
        let c = Paragraph::new(self.model.status_bar_text.as_str()).style(
            Style::default()
                .bg(COLOR_SCHEME.status_bar_bg)
                .fg(COLOR_SCHEME.status_bar_fg),
        );
        frame.render_widget(c, area);
    }

    fn main_view(&mut self, frame: &mut Frame, area: Rect) {
        let columns =
            Layout::horizontal([Constraint::Percentage(30), Constraint::Fill(1)]).split(area);
        let right_rows = Layout::vertical([Constraint::Percentage(40), Constraint::Percentage(60)])
            .split(columns[1]);
        frame.render_widget(Clear, area);
        frame.render_widget(&mut self.model.mbox_pane, columns[0]);
        frame.render_widget(&mut self.model.emails_pane, right_rows[0]);
        frame.render_widget(&mut self.model.content_pane, right_rows[1]);
    }

    fn event_poller(key_events: mpsc::Sender<Message>) {
        loop {
            match event::read() {
                Ok(Event::Key(key)) => {
                    if key.kind == event::KeyEventKind::Press {
                        let _ = key_events.send(Message::KeyPress(key));
                    }
                }
                Ok(_) => {}
                Err(_) => return,
            }
        }
    }

    fn compose_view(&mut self, frame: &mut Frame, area: Rect) {
        self.main_view(frame, area);
        frame.render_widget(self.model.compose_window.as_ref().unwrap(), area);
    }

    fn error_view(&mut self, frame: &mut Frame, area: Rect) {
        self.render(
            self.model.prev_running_state.as_ref().unwrap().clone(),
            frame,
        );
        let hint = " Press Enter or Esc to dismiss ";
        let window_area = centered_rect(area, 16, 10, 16, hint.len() as u16 + 2);
        let block = Block::bordered()
            .title(" Error ")
            .title_bottom(hint)
            .title_alignment(ratatui::layout::Alignment::Center)
            .border_type(ratatui::widgets::BorderType::Double)
            .title_style(Style::default().bold())
            .border_style(COLOR_SCHEME.err_text_style());
        let msg = Paragraph::new(self.model.error_message.as_ref().unwrap().to_string())
            .style(COLOR_SCHEME.err_text_style())
            .centered()
            .wrap(Wrap { trim: false })
            .block(block);
        frame.render_widget(Clear, window_area);
        frame.render_widget(msg, window_area);
    }

    fn reindex_view(&mut self, frame: &mut Frame, area: Rect) {
        self.main_view(frame, area);
        let window_area = centered_rect(area, 50, 10, 8, 20);
        let style = Style::default()
            .fg(COLOR_SCHEME.text_fg)
            .bg(COLOR_SCHEME.text_bg);
        let status = &self.model.reindex_status;

        let block = Block::bordered()
            .title(format!(" Reindexing {} ", status.mailbox))
            .title_alignment(ratatui::layout::Alignment::Left)
            .border_type(ratatui::widgets::BorderType::Rounded)
            .border_style(style);
        let layout = Layout::horizontal(vec![Constraint::Fill(1), Constraint::Fill(9)])
            .spacing(1)
            .split(block.inner(window_area).inner(Margin::new(2, 2)));
        let label = Paragraph::new(format!("{}/{}", status.current, status.total))
            .style(style)
            .alignment(ratatui::layout::HorizontalAlignment::Left);
        let ratio = if status.total != 0 {
            status.current as f64 / status.total as f64
        } else {
            0f64
        };
        let bar = LineGauge::default()
            .style(style)
            .filled_symbol("⣿")
            .unfilled_symbol("⣿")
            .filled_style(
                style
                    .fg(COLOR_SCHEME.progress_fg)
                    .bg(COLOR_SCHEME.progress_bg),
            )
            .unfilled_style(style)
            .ratio(ratio);

        frame.render_widget(Clear, window_area);
        frame.render_widget(block, window_area);
        frame.render_widget(label, layout[0]);
        frame.render_widget(bar, layout[1]);
    }

    fn handle_key(&self, key: event::KeyEvent) -> Option<Message> {
        match self.model.running_state {
            RunningState::MainView => match key.code {
                KeyCode::Char('e') => Some(Message::Error(Box::from("some test error"))),
                KeyCode::Char('q') => Some(Message::Quit),
                KeyCode::Left | KeyCode::Char('h') => Some(Message::Scroll(ScrollDirection::Left)),
                KeyCode::Down | KeyCode::Char('j') => Some(Message::Scroll(ScrollDirection::Down)),
                KeyCode::Up | KeyCode::Char('k') => Some(Message::Scroll(ScrollDirection::Up)),
                KeyCode::Right | KeyCode::Char('l') => {
                    Some(Message::Scroll(ScrollDirection::Right))
                }
                KeyCode::Char('r') => {
                    if key.modifiers == KeyModifiers::CONTROL | KeyModifiers::ALT {
                        Some(Message::ReindexMailbox(
                            self.model.mbox_pane.current_mailbox(),
                        ))
                    } else if matches!(
                        self.model.active_pane,
                        ActivePane::Emails | ActivePane::Content
                    ) {
                        Some(Message::StartComposingMail(ComposeMode::Reply(false)))
                    } else {
                        None
                    }
                }
                KeyCode::Char('R') => {
                    if matches!(
                        self.model.active_pane,
                        ActivePane::Emails | ActivePane::Content
                    ) {
                        Some(Message::StartComposingMail(ComposeMode::Reply(true)))
                    } else {
                        None
                    }
                }
                KeyCode::Char('v') if matches!(self.model.active_pane, ActivePane::Mailboxes) => {
                    Some(Message::ToggleMailboxVisibility {
                        mailbox: self.model.mbox_pane.current_mailbox(),
                        visible: false,
                    })
                }
                KeyCode::Char('c') | KeyCode::Char('n') => {
                    Some(Message::StartComposingMail(ComposeMode::New))
                }
                KeyCode::Tab => Some(Message::FocusNext),
                KeyCode::BackTab => Some(Message::FocusPrev),
                KeyCode::Char('a') if matches!(self.model.active_pane, ActivePane::Emails) => {
                    Some(Message::ArchiveSelectedEmails)
                }
                _ => None,
            },
            RunningState::Done => None,
            RunningState::ComposeMail => match key.code {
                KeyCode::Esc if self.model.last_key.is_double(&KeyCode::Esc) => {
                    Some(Message::CancelComposingMail)
                }
                KeyCode::Tab => Some(Message::FocusNext),
                KeyCode::BackTab => Some(Message::FocusPrev),
                KeyCode::Enter if key.modifiers == KeyModifiers::ALT => {
                    Some(Message::EmailComposed)
                }
                KeyCode::Char('s') if key.modifiers == KeyModifiers::CONTROL => {
                    Some(Message::EmailComposed)
                }
                _ => Some(Message::TextInput(key)),
            },
            RunningState::Reindex => match key.code {
                KeyCode::Char('q') => Some(Message::Quit),
                _ => None,
            },
            RunningState::Error => match key.code {
                KeyCode::Enter | KeyCode::Esc => Some(Message::ErrorAck),
                _ => None,
            },
        }
    }

    fn update(&mut self, msg: Message) -> Result<Option<Message>> {
        if self.model.status_bar_ts.elapsed() > Duration::from_secs(5) {
            self.model.status_bar_text.clear();
        }
        Ok(match msg {
            Message::Noop => None,
            Message::Error(msg) => {
                error!(
                    "error in running state {:?}, prev state {:?}: {msg}",
                    self.model.running_state, self.model.prev_running_state
                );
                if self.model.prev_running_state.is_none() {
                    self.model.prev_running_state = Some(self.model.running_state.clone());
                }
                self.model.running_state = RunningState::Error;
                if let Some(s) = &mut self.model.error_message {
                    s.push('\n');
                    s.push_str(&msg);
                } else {
                    self.model.error_message = Some(String::from(msg));
                };
                None
            }
            Message::ErrorAck => {
                self.model.running_state = self.model.prev_running_state.take().unwrap();
                self.model.error_message = None;
                None
            }
            Message::KeyPress(k) => {
                let r = self.handle_key(k);
                self.model.last_key.save(&k.code);
                r
            }
            Message::TextInput(k) => self.process_input(k)?,
            Message::Scroll(direction) => self.handle_scroll(direction),
            Message::FocusNext => self.change_focus(true)?,
            Message::FocusPrev => self.change_focus(false)?,
            Message::Quit => {
                self.model.running_state = RunningState::Done;
                None
            }
            Message::ReindexStatus(status) => {
                if status.done {
                    self.model.running_state = RunningState::MainView
                }
                self.model.reindex_status = status;
                None
            }
            Message::ReindexMailbox(mailbox) => self
                .start_mailbox_reindex(&mailbox)
                .context("starting mailbox reindex")?,
            Message::LoadMoreMails(selector) => self
                .load_more_emails(&self.model.mbox_pane.current_mailbox(), &selector)
                .context("loading more emails to view")?,
            Message::MailboxChange(mailbox) => {
                self.load_mailbox(&mailbox).context("loading mailbox")?
            }
            Message::MailboxRefresh(mailbox) => self
                .refresh_mailbox(&mailbox)
                .context("refreshing mailbox")?,
            Message::Batch(messages) => self
                .process_batch(messages)
                .context("processing batch message")?,
            Message::SelectedEmail(uid) => self.load_email(uid).context("loading email content")?,
            Message::MailboxMetadata(mailbox) => {
                mailbox
                    .save_to_db(&self.db)
                    .context("updating mailbox metadata")?;
                None
            }
            Message::NewEmails { mailbox, emails } => self
                .save_emails(&mailbox, emails)
                .context("saving new emails")?,
            Message::VanishedEmails { mailbox, uids } => self
                .drop_emails(&mailbox, uids)
                .context("dropping emails")?,
            Message::ToggleMailboxVisibility { mailbox, visible } => self
                .set_mailbox_visibility(&mailbox, visible)
                .context("setting mailbox visibility")?,
            Message::Status(msg) => {
                self.model.status_bar_text = msg.into_string();
                self.model.status_bar_ts = Instant::now();
                None
            }
            Message::StartComposingMail(mode) => {
                self.model.running_state = RunningState::ComposeMail;
                let account = self.model.mbox_pane.current_mailbox().account;
                let email = self.model.accounts.get(&account).unwrap().email.clone();
                let w = match mode {
                    ComposeMode::New => ComposeView::new_mail(account, email),
                    ComposeMode::Reply(all) => {
                        if let Some(msg) = self.model.content_pane.email.as_ref() {
                            ComposeView::new_reply(account, email, msg, all)
                        } else {
                            ComposeView::new_mail(account, email)
                        }
                    }
                };
                self.model.compose_window = Some(w);
                None
            }
            Message::CancelComposingMail => {
                self.model.running_state = RunningState::MainView;
                None
            }
            Message::EmailComposed => self.send_composed_email()?,
            Message::EmailSent => {
                self.model.running_state = RunningState::MainView;
                self.model.compose_window = None;
                None
            }
            Message::ArchiveSelectedEmails => self.archive_emails()?,
        })
    }

    fn process_batch(&mut self, messages: Vec<Message>) -> Result<Option<Message>> {
        let mut results = Vec::new();
        for msg in messages {
            match self.update(msg) {
                Ok(Some(r)) => results.push(r),
                Err(e) => results.push(Message::Error(format!("{e:#}").into_boxed_str())),
                _ => {}
            }
        }
        if results.len() > 1 {
            Ok(Some(Message::Batch(results)))
        } else {
            Ok(results.pop())
        }
    }

    fn archive_emails(&self) -> Result<Option<Message>> {
        let Some(email) = self.model.emails_pane.current_email() else {
            return Ok(None);
        };
        let mailbox = self.model.mbox_pane.current_mailbox();
        let mut client = self
            .model
            .accounts
            .get(&mailbox.account)
            .context("unknown mailbox")?
            .get_client()
            .context("getting client")?;
        imap::move_messages(
            &mut client,
            vec![email.uid],
            mailbox.mailbox.to_string(),
            String::from("Archive"),
        )?;
        Ok(None)
    }

    fn send_composed_email(&mut self) -> Result<Option<Message>> {
        let (account, email) = self
            .model
            .compose_window
            .as_ref()
            .context("no compose window?")?
            .get_composed_email()
            .context("composing email")?;
        let account = self
            .model
            .accounts
            .get(&account)
            .context("composed message uses unknown account")?;
        let creds = lettre::transport::smtp::authentication::Credentials::new(
            account.smtp_user.clone().into_string(),
            account.smtp_password.clone().into_string(),
        );
        let mailer = lettre::SmtpTransport::from_url(&account.smtp_url)
            .context("creating SMTP transport")?
            .credentials(creds)
            .build();
        let events = self.events_tx.clone();
        thread::spawn(move || match mailer.send(&email).context("sending mail") {
            Ok(resp) => {
                if resp.is_positive() {
                    let _ = events.send(Message::Status(Box::from("email sent successfully")));
                } else {
                    // TODO: move failed email to drafts
                    let _ = events.send(Message::Error(
                        format!("error sending mail: {resp:?}").into_boxed_str(),
                    ));
                }
            }
            Err(e) => {
                // TODO: move failed email to drafts
                let _ = events.send(Message::Error(
                    format!("error sending mail: {e:#}").into_boxed_str(),
                ));
            }
        });

        Ok(Some(Message::EmailSent))
    }

    fn process_input(&mut self, k: event::KeyEvent) -> Result<Option<Message>> {
        match self.model.running_state {
            RunningState::ComposeMail => {
                Ok(self.model.compose_window.as_mut().unwrap().key_input(k))
            }
            _ => Ok(None),
        }
    }

    fn set_mailbox_visibility(
        &mut self,
        mailbox: &Mailbox,
        visible: bool,
    ) -> Result<Option<Message>> {
        let hidden = if visible { 0 } else { 1 };
        self.db.execute(
            "UPDATE mailboxes SET hidden=?1 WHERE account = ?2 AND name = ?3",
            (hidden, &mailbox.account, &mailbox.mailbox),
        )?;
        if !visible {
            Ok(self.model.mbox_pane.hide_current_mailbox())
        } else {
            Ok(None)
        }
    }

    fn load_email(&mut self, uid: Option<u32>) -> Result<Option<Message>> {
        let Some(uid) = uid else {
            self.model.content_pane.email = None;
            return Ok(None);
        };
        let mailbox = self.model.mbox_pane.current_mailbox();
        self.model.content_pane.email =
            Some(Email::load_from_db(&mailbox, uid, &self.db)?.ok_or(anyhow!("email not found"))?);
        Ok(None)
    }

    fn save_emails(&mut self, mailbox: &Mailbox, emails: Vec<Email>) -> Result<Option<Message>> {
        debug!("saving {} emails", emails.len());
        for email in emails {
            email.save_to_db(mailbox, &mut self.db)?;
        }
        let current_mbox = self.model.mbox_pane.current_mailbox();
        if &current_mbox == mailbox {
            Ok(Some(Message::MailboxRefresh(current_mbox)))
        } else {
            Ok(None)
        }
    }

    fn drop_emails(&mut self, mailbox: &Mailbox, uids: Vec<u32>) -> Result<Option<Message>> {
        Email::drop_uids(mailbox, &uids, &mut self.db).context("dropping vanished emails")?;
        let current_mbox = self.model.mbox_pane.current_mailbox();
        if &current_mbox == mailbox {
            Ok(Some(Message::MailboxRefresh(current_mbox)))
        } else {
            Ok(None)
        }
    }

    fn handle_scroll(&mut self, d: ScrollDirection) -> Option<Message> {
        match self.model.active_pane {
            ActivePane::Mailboxes => self.model.mbox_pane.scroll(d),
            ActivePane::Emails => self.model.emails_pane.scroll(d),
            ActivePane::Content => self.model.content_pane.scroll(d),
        }
    }

    fn change_focus(&mut self, forward: bool) -> Result<Option<Message>> {
        match self.model.running_state {
            RunningState::MainView => {
                self.model.active_pane = if forward {
                    match self.model.active_pane {
                        ActivePane::Mailboxes => ActivePane::Emails,
                        ActivePane::Emails => ActivePane::Content,
                        ActivePane::Content => ActivePane::Mailboxes,
                    }
                } else {
                    match self.model.active_pane {
                        ActivePane::Mailboxes => ActivePane::Content,
                        ActivePane::Emails => ActivePane::Mailboxes,
                        ActivePane::Content => ActivePane::Emails,
                    }
                };
                self.model.mbox_pane.focused = false;
                self.model.emails_pane.focused = false;
                self.model.content_pane.focused = false;
                match self.model.active_pane {
                    ActivePane::Mailboxes => self.model.mbox_pane.focused = true,
                    ActivePane::Emails => self.model.emails_pane.focused = true,
                    ActivePane::Content => self.model.content_pane.focused = true,
                }
                Ok(None)
            }
            RunningState::ComposeMail => {
                if forward {
                    Ok(self.model.compose_window.as_mut().unwrap().focus_next())
                } else {
                    Ok(self.model.compose_window.as_mut().unwrap().focus_prev())
                }
            }
            _ => Ok(None),
        }
    }

    fn load_mailbox(&mut self, mailbox: &Mailbox) -> Result<Option<Message>> {
        let emails = {
            Envelope::load_many(mailbox, &EmailSelector::Latest, 50, &self.db)
                .context("loading mailbox")?
        };
        self.model.emails_pane.emails = VecDeque::from(emails);
        self.model.emails_pane.selected_email = 0;
        Ok(self.model.emails_pane.select_email(0))
    }

    fn refresh_mailbox(&mut self, mailbox: &Mailbox) -> Result<Option<Message>> {
        let Some(current_email) = self.model.emails_pane.current_email() else {
            debug!("no current email");
            return self.load_mailbox(mailbox);
        };
        let selected_uid = current_email.uid;
        let emails_before = Envelope::load_many(
            mailbox,
            &EmailSelector::Before {
                ts: *current_email.get_ts(),
                uid: current_email.uid,
                inclusive: false,
            },
            50,
            &self.db,
        )?;
        let emails_after = Envelope::load_many(
            mailbox,
            &EmailSelector::After {
                ts: *current_email.get_ts(),
                uid: current_email.uid,
                inclusive: true,
            },
            50,
            &self.db,
        )?;
        let mut new_idx = emails_after.len();

        {
            let emails = &mut self.model.emails_pane.emails;
            emails.clear();
            for (i, email) in emails_after.into_iter().enumerate() {
                if email.uid == selected_uid {
                    new_idx = i
                }
                emails.push_back(email);
            }
            for email in emails_before {
                emails.push_back(email);
            }
        }

        Ok(self.model.emails_pane.select_email(new_idx))
    }

    fn load_more_emails(
        &mut self,
        mailbox: &Mailbox,
        selector: &EmailSelector,
    ) -> Result<Option<Message>> {
        let emails =
            Envelope::load_many(mailbox, selector, 10, &self.db).context("loading mailbox")?;
        match selector {
            EmailSelector::Latest => {}
            EmailSelector::Before { .. } => self.model.emails_pane.append_emails(emails),
            EmailSelector::After { .. } => self.model.emails_pane.prepend_emails(emails),
        }
        Ok(None)
    }

    fn start_mailbox_reindex(&mut self, mailbox: &Mailbox) -> Result<Option<Message>> {
        self.model.running_state = RunningState::Reindex;
        self.model.reindex_status = ReindexStatus {
            mailbox: mailbox.clone(),
            ..Default::default()
        };
        let notifications = self.events_tx.clone();
        self.db
            .execute(
                "DELETE FROM emails WHERE account=?1 AND mailbox=?2",
                [&mailbox.account, &mailbox.mailbox],
            )
            .context("cleaning up db")?;
        self.db
            .execute(
                "DELETE FROM email_attachements WHERE account=?1 AND mailbox=?2",
                [&mailbox.account, &mailbox.mailbox],
            )
            .context("cleaning up db")?;

        let mb = mailbox.clone();
        let account = self.model.accounts.get(&mb.account).unwrap().clone();
        thread::spawn(
            move || match imap::reindex_mailbox(&account, &mb, notifications.clone()) {
                Ok(_) => {
                    let _ = notifications.send(Message::ReindexStatus(ReindexStatus {
                        mailbox: mb,
                        current: 0,
                        total: 0,
                        done: true,
                    }));
                }
                Err(e) => {
                    println!("{e:#}");
                }
            },
        );
        Ok(None)
    }

    fn start_mailbox_updaters(&mut self) -> Result<()> {
        for account in self.model.accounts.values() {
            let notifications = self.events_tx.clone();
            let acc_mailboxes = account
                .get_mailboxes(&self.db)
                .context("loading mailboxes for account")?;
            let account = account.clone();
            thread::spawn(move || {
                imap::mailboxes_update_loop(
                    account,
                    acc_mailboxes,
                    Duration::from_secs(60),
                    notifications,
                );
            });
        }
        Ok(())
    }

    fn start_inbox_watchers(&mut self) -> Result<()> {
        let accounts = Account::load_all(&self.db).context("loading accounts")?;
        for (_, account) in accounts {
            let notifications = self.events_tx.clone();
            thread::spawn(move || {
                let mailbox = Mailbox {
                    account: account.name.clone(),
                    mailbox: Box::from("Inbox"),
                };
                loop {
                    if let Err(e) = imap::watch_mailbox(&account, &mailbox, notifications.clone()) {
                        error!("inbox watcher terminated: {e:#}");
                    }
                }
            });
        }
        Ok(())
    }
}
