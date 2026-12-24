use std::collections::HashMap;
use std::fmt::Debug;
use std::fmt::Display;
use std::time::Instant;

use crate::imap::get_account_mailboxes;
use crate::model::EmailSelector;
use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use io_imap::client::ImapClient;
use io_imap::client::ImapClientStd;
use io_imap::client::ImapClientStdConnectOptions;
use io_imap::rfc3501::login::ImapLoginOptions;
use io_imap::types::core::VecN;
use io_imap::types::extensions::enable::CapabilityEnable;
use rusqlite::Connection;
use rusqlite::types::ToSqlOutput;
use time::OffsetDateTime;
use tracing::debug;

enum AddrType {
    From,
    To,
    Sender,
    Cc,
    Bcc,
}

impl rusqlite::ToSql for AddrType {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        Ok(match self {
            AddrType::From => ToSqlOutput::from(1),
            AddrType::To => ToSqlOutput::from(2),
            AddrType::Sender => ToSqlOutput::from(3),
            AddrType::Cc => ToSqlOutput::from(4),
            AddrType::Bcc => ToSqlOutput::from(5),
        })
    }
}

impl rusqlite::types::FromSql for AddrType {
    fn column_result(v: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        match u32::column_result(v)? {
            1 => Ok(AddrType::From),
            2 => Ok(AddrType::To),
            3 => Ok(AddrType::Sender),
            4 => Ok(AddrType::Cc),
            5 => Ok(AddrType::Bcc),
            _ => Err(rusqlite::types::FromSqlError::InvalidType),
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Address {
    pub(crate) email: Box<str>,
    pub(crate) name: Option<Box<str>>,
}

impl Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.name {
            Some(n) => write!(f, "{n} <{}>", self.email),
            None => write!(f, "{}", self.email),
        }
    }
}

impl From<&Address> for Box<str> {
    fn from(a: &Address) -> Self {
        Box::from(format!("{a}"))
    }
}

impl From<&Address> for String {
    fn from(a: &Address) -> Self {
        format!("{a}")
    }
}

impl From<&imap_proto::types::Address<'_>> for Address {
    fn from(value: &imap_proto::Address<'_>) -> Self {
        Self {
            email: Box::from(format!(
                "{}@{}",
                parse_str(value.mailbox.unwrap_or_default()),
                parse_str(value.host.unwrap_or_default())
            )),
            name: value.name.map(parse_str),
        }
    }
}

impl From<&mail_parser::Addr<'_>> for Address {
    fn from(a: &mail_parser::Addr<'_>) -> Self {
        let email = match &a.address {
            Some(v) => Box::from(v.as_ref()),
            None => Box::from(""),
        };
        let name = a.name.as_ref().map(|v| Box::from(v.as_ref()));
        Self { email, name }
    }
}

impl Address {
    pub(crate) fn multiple(addr: &mail_parser::Address) -> Vec<Self> {
        match addr {
            mail_parser::Address::List(addrs) => addrs.iter().map(Address::from).collect(),
            mail_parser::Address::Group(groups) => groups
                .iter()
                .flat_map(|group| {
                    group
                        .addresses
                        .iter()
                        .map(Address::from)
                        .collect::<Vec<Address>>()
                })
                .collect(),
        }
    }
}

pub(crate) struct Envelope {
    pub(crate) uid: u32,
    pub(crate) message_id: Option<Box<str>>,
    pub(crate) subject: Box<str>,
    pub(crate) timestamp: Option<OffsetDateTime>,
    pub(crate) internal_timestamp: OffsetDateTime,
    pub(crate) sender: Option<Address>,
    pub(crate) from: Option<Address>,
    pub(crate) to: Vec<Address>,
    pub(crate) cc: Vec<Address>,
    pub(crate) bcc: Vec<Address>,
    pub(crate) seen: bool,
    pub(crate) in_reply_to: Option<Box<str>>,
}

impl Envelope {
    const SQL_ROWS: &'static str =
        "uid, message_id, timestamp, internal_timestamp, subject, in_reply_to, seen";

    pub(crate) fn get_ts(&self) -> &OffsetDateTime {
        if let Some(ts) = &self.timestamp {
            ts
        } else {
            &self.internal_timestamp
        }
    }

    pub(crate) fn load(mailbox: &Mailbox, uid: u32, db: &Connection) -> Result<Option<Self>> {
        let mut result = match db.query_row(
            &format!(
                "SELECT {}
            FROM emails
            WHERE account = ?1 AND mailbox = ?2 AND uid = ?3",
                Self::SQL_ROWS
            ),
            (&mailbox.account, &mailbox.mailbox, uid),
            |r| Self::try_from(r),
        ) {
            Ok(r) => r,
            Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
            Err(e) => return Err(anyhow!("querying database: {e:#}")),
        };

        let mut stmt = db.prepare(
            "SELECT type, name, email FROM email_addresses WHERE uid = ?1 AND email IS NOT NULL",
        )?;
        let mut rows = stmt.query((uid,))?;
        while let Some(r) = rows.next()? {
            let (addr_type, name, email): (AddrType, Option<Box<str>>, Box<str>) =
                (r.get(0)?, r.get(1)?, r.get(2)?);
            let addr = Address { email, name };
            match addr_type {
                AddrType::From => result.from = Some(addr),
                AddrType::To => result.to.push(addr),
                AddrType::Sender => result.sender = Some(addr),
                AddrType::Cc => result.cc.push(addr),
                AddrType::Bcc => result.bcc.push(addr),
            };
        }
        Ok(Some(result))
    }

    pub(crate) fn load_many(
        mailbox: &Mailbox,
        selector: &EmailSelector,
        amount: usize,
        db: &Connection,
    ) -> Result<Vec<Self>> {
        let start = Instant::now();
        let condition = match selector {
            EmailSelector::Latest => "1",
            EmailSelector::Before { ts, uid, inclusive } => &format!(
                "COALESCE(timestamp, internal_timestamp) <= {} AND uid {} {}",
                ts.unix_timestamp(),
                if *inclusive { "<=" } else { "<" },
                uid
            ),
            EmailSelector::After { ts, uid, inclusive } => &format!(
                "COALESCE(timestamp, internal_timestamp) >= {} AND uid {} {}",
                ts.unix_timestamp(),
                if *inclusive { ">=" } else { ">" },
                uid
            ),
        };
        let mut stmt = db.prepare(&format!(
            "SELECT {}
            FROM emails
            WHERE account = ?1 AND mailbox = ?2 AND ( {} )
            ORDER BY COALESCE(timestamp, internal_timestamp) DESC, uid DESC
            LIMIT ?3",
            Self::SQL_ROWS,
            condition
        ))?;
        let mut rows = stmt.query((&mailbox.account, &mailbox.mailbox, amount as u32))?;
        let mut emails = HashMap::with_capacity(10);
        while let Some(r) = rows.next()? {
            let msg = Self::try_from(r)?;
            emails.insert(msg.uid, msg);
        }

        // now load all addresses
        let placeholders = std::iter::repeat_n("?", emails.len())
            .collect::<Vec<_>>()
            .join(",");
        let mut stmt = db.prepare(&format!(
            "SELECT uid, type, name, email FROM email_addresses WHERE uid IN ( {placeholders} ) AND email IS NOT NULL"
        ))?;
        let mut rows = stmt.query(rusqlite::params_from_iter(emails.keys()))?;
        while let Some(r) = rows.next()? {
            let (uid, addr_type, name, email): (u32, AddrType, Option<Box<str>>, Box<str>) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            let addr = Address { email, name };
            match addr_type {
                AddrType::From => emails.entry(uid).and_modify(|v| v.from = Some(addr)),
                AddrType::To => emails.entry(uid).and_modify(|v| v.to.push(addr)),
                AddrType::Sender => emails.entry(uid).and_modify(|v| v.sender = Some(addr)),
                AddrType::Cc => emails.entry(uid).and_modify(|v| v.cc.push(addr)),
                AddrType::Bcc => emails.entry(uid).and_modify(|v| v.bcc.push(addr)),
            };
        }

        let mut result: Vec<Self> = emails.into_values().collect();
        result.sort_unstable_by(|a, b| b.get_ts().cmp(a.get_ts()));
        debug!(
            "loaded {} emails from {mailbox} in {:#?}",
            result.len(),
            start.elapsed()
        );
        Ok(result)
    }
}

impl TryFrom<&rusqlite::Row<'_>> for Envelope {
    type Error = rusqlite::Error;

    /// Warning: columns in row are fixed, see Envelope::SQL_ROWS
    fn try_from(r: &rusqlite::Row) -> Result<Self, rusqlite::Error> {
        let subject: Option<Box<str>> = r.get(4)?;
        Ok(Self {
            uid: r.get(0)?,
            message_id: r.get(1)?,
            subject: subject.unwrap_or(Box::from("")),
            timestamp: match r.get(2)? {
                Some(v) => OffsetDateTime::from_unix_timestamp(v).ok(),
                None => None,
            },
            internal_timestamp: OffsetDateTime::from_unix_timestamp(r.get(3)?).unwrap(),
            sender: None,
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            in_reply_to: r.get(5)?,
            seen: r.get(6)?,
        })
    }
}

impl Display for Envelope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "<subject: '{:?}', uid {}, from {:?}, to {:?}>",
            self.subject.as_ref(),
            self.uid,
            self.from,
            self.to
        )
    }
}

impl Debug for Envelope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}/{}", self.message_id, self.get_ts())
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct Mailbox {
    pub(crate) account: Box<str>,
    pub(crate) mailbox: Box<str>,
}

impl Display for Mailbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.account, self.mailbox)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct MailboxWithMetadata {
    pub(crate) inner: Mailbox,
    pub(crate) uid_validity: u32,
    pub(crate) highest_mod_seq: u64,
}

impl Display for MailboxWithMetadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Display::fmt(&self.inner, f)
    }
}

impl MailboxWithMetadata {
    pub(crate) fn load_all(update: bool, db: &mut Connection) -> Result<Vec<Self>> {
        let mut mailboxes = Vec::with_capacity(3);
        if !update {
            let mut stmt = db.prepare(
            "SELECT account, name, uid_validity, highest_mod_seq FROM mailboxes WHERE hidden = 0 ORDER BY account, lower(name) ASC",
        )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                mailboxes.push(MailboxWithMetadata {
                    inner: Mailbox {
                        account: row.get(0)?,
                        mailbox: row.get(1)?,
                    },
                    uid_validity: row.get(2)?,
                    highest_mod_seq: row.get::<_, i64>(3)? as u64,
                });
            }
            return Ok(mailboxes);
        }

        let accounts = Account::load_all(db).context("loading accounts")?;
        let tx = db.transaction().context("starting transaction")?;
        {
            let mut stmt = tx.prepare(
                "
        INSERT into mailboxes (account, name, uid_validity, highest_mod_seq )
        VALUES (?1, ?2, ?3, ?4)
        ON CONFLICT (account, name) DO UPDATE SET
            uid_validity=excluded.uid_validity,
            highest_mod_seq=excluded.highest_mod_seq
        ",
            )?;
            for (acc_name, account) in &accounts {
                let mboxes = get_account_mailboxes(account).context("getting account mailboxes")?;
                for m in mboxes {
                    stmt.execute((
                        acc_name,
                        m.inner.mailbox.clone(),
                        m.uid_validity,
                        m.highest_mod_seq as i64,
                    ))?;
                    mailboxes.push(m);
                }
            }
        }
        tx.commit().context("committing transaction")?;
        Ok(mailboxes)
    }

    pub(crate) fn save_to_db(&self, db: &Connection) -> Result<()> {
        db.execute(
            "
            INSERT INTO mailboxes(account, name, uid_validity, highest_mod_seq)
            VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT (account, name) DO UPDATE SET
                uid_validity=excluded.uid_validity,
                highest_mod_seq=excluded.highest_mod_seq
            ",
            (
                &self.inner.account,
                &self.inner.mailbox,
                self.uid_validity,
                self.highest_mod_seq as i64,
            ),
        )
        .context("upserting mailbox metadata")?;
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct Account {
    pub(crate) name: Box<str>,
    pub(crate) email: Box<str>,
    pub(crate) imap_url: url::Url,
    pub(crate) imap_user: Box<str>,
    pub(crate) imap_password: Box<str>,
    pub(crate) imap_starttls: bool,
    pub(crate) smtp_url: Box<str>,
    pub(crate) smtp_user: Box<str>,
    pub(crate) smtp_password: Box<str>,
}

impl Account {
    pub(crate) fn load(name: &str, db: &Connection) -> Result<Self> {
        let (
            email,
            host,
            port,
            imap_user,
            imap_password,
            imap_starttls,
            smtp_host,
            smtp_port,
            smtp_user,
            smtp_password,
            smtp_starttls,
        ): (
            Box<str>,
            Box<str>,
            u16,
            Box<str>,
            Box<str>,
            bool,
            Box<str>,
            u16,
            Box<str>,
            Box<str>,
            bool,
        ) = db.query_one(
            "SELECT
                    email, imap_host, imap_port, imap_login, imap_password, imap_starttls,
                    smtp_host, smtp_port, smtp_login, smtp_password, smtp_starttls
                FROM accounts WHERE name=?1",
            [name],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                ))
            },
        )?;

        let smtp_url = if smtp_starttls {
            format!("smtp://{smtp_user}:{smtp_password}@{smtp_host}:{smtp_port}?tls=required")
                .into_boxed_str()
        } else {
            format!("smtps://{smtp_user}:{smtp_password}@{smtp_host}:{smtp_port}").into_boxed_str()
        };
        Ok(Self {
            name: Box::from(name),
            email,
            imap_url: url::Url::parse(&format!(
                "{}://{host}:{port}",
                if imap_starttls { "imap" } else { "imaps" }
            ))?,
            imap_user,
            imap_password,
            imap_starttls,
            smtp_url,
            smtp_user,
            smtp_password,
        })
    }

    pub(crate) fn get_mailboxes(&self, db: &Connection) -> Result<Vec<MailboxWithMetadata>> {
        let mut mailboxes = Vec::with_capacity(3);
        let mut stmt = db.prepare(
            "SELECT account, name, uid_validity, highest_mod_seq FROM mailboxes WHERE account = ?1 AND hidden = 0 ORDER BY lower(name) ASC",
        )?;
        let mut rows = stmt.query([&self.name])?;
        while let Some(row) = rows.next()? {
            mailboxes.push(MailboxWithMetadata {
                inner: Mailbox {
                    account: row.get(0)?,
                    mailbox: row.get(1)?,
                },
                uid_validity: row.get(2)?,
                highest_mod_seq: row.get::<_, i64>(3)? as u64,
            });
        }
        Ok(mailboxes)
    }

    pub(crate) fn get_client(&self) -> Result<ImapClientStd> {
        let mut opts = ImapClientStdConnectOptions::default();
        opts.session.starttls = self.imap_starttls;
        let (mut client, _) =
            ImapClientStd::connect(&self.imap_url, opts).context("connecting to IMAP server")?;

        client
            .login(
                &self.imap_user,
                &self.imap_password,
                ImapLoginOptions::default(),
            )
            .context("authenticating with IMAP server")?;
        client
            .enable(VecN::from([CapabilityEnable::try_from("QRESYNC").unwrap()]))
            .context("requesting QRESYNC cap")?;
        Ok(client)
    }

    pub(crate) fn load_all(db: &Connection) -> Result<HashMap<Box<str>, Self>> {
        let mut stmt = db.prepare("SELECT name FROM accounts")?;
        let mut rows = stmt.query([])?;
        let mut result = HashMap::new();
        while let Some(r) = rows.next()? {
            let name: Box<str> = r.get(0)?;
            let acc = Self::load(&name, db)?;
            result.insert(name, acc);
        }

        Ok(result)
    }
}

#[derive(Debug)]
pub(crate) struct Email {
    pub(crate) envelope: Envelope,
    pub(crate) body: Option<Box<str>>,
    pub(crate) attachements: Vec<(Box<str>, Vec<u8>)>,
}

impl Default for Email {
    fn default() -> Self {
        Self {
            envelope: Envelope {
                internal_timestamp: OffsetDateTime::now_utc(),
                from: Default::default(),
                to: Default::default(),
                sender: Default::default(),
                cc: Default::default(),
                bcc: Default::default(),
                subject: Default::default(),
                in_reply_to: Default::default(),
                seen: Default::default(),
                uid: 0,
                message_id: None,
                timestamp: None,
            },
            body: Default::default(),
            attachements: Default::default(),
        }
    }
}

impl Display for Email {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "<{}, body: {} bytes, {} attachements>",
            self.envelope,
            self.body.as_ref().map_or(0, |b| b.len()),
            self.attachements.len(),
        )
    }
}

impl Email {
    pub(crate) fn load_from_db(
        mailbox: &Mailbox,
        uid: u32,
        db: &Connection,
    ) -> Result<Option<Self>> {
        let Some(envelope) = Envelope::load(mailbox, uid, db)? else {
            return Ok(None);
        };
        let email = db
            .query_one(
                "SELECT
                    body
                 FROM emails
                 WHERE account=?1 AND mailbox=?2 AND uid=?3",
                (&mailbox.account, &mailbox.mailbox, uid),
                |r| {
                    Ok(Email {
                        envelope,
                        body: r.get(0)?,
                        attachements: Vec::new(),
                    })
                },
            )
            .context("loading email metadata")?;
        Ok(Some(email))
    }

    pub(crate) fn save_to_db(&self, mailbox: &Mailbox, db: &mut Connection) -> Result<()> {
        debug!("saving email {self} to {mailbox}");
        let tx = db.transaction().context("starting transaction")?;
        match tx.execute(
            "INSERT INTO emails (
                account, mailbox, uid, message_id, timestamp, internal_timestamp,
                subject, in_reply_to, seen, body
            ) VALUES (
                ?1, ?2, ?3, ?4, 
                ?5, ?6, ?7, ?8, ?9, ?10
            )",
            (
                &mailbox.account,
                &mailbox.mailbox,
                self.envelope.uid,
                &self.envelope.message_id,
                self.envelope.timestamp.map(|v| v.unix_timestamp()),
                self.envelope.internal_timestamp.unix_timestamp(),
                &self.envelope.subject,
                &self.envelope.in_reply_to,
                self.envelope.seen,
                &self.body,
            ),
        ) {
            Err(rusqlite::Error::SqliteFailure(sql_err, extra)) => match sql_err.code {
                rusqlite::ErrorCode::ConstraintViolation => {
                    // we may have duplicates when mailbox watcher and updater race to save the email,
                    debug!(
                        "duplicate email {} in {:?}, ignoring",
                        self.envelope.uid, mailbox
                    );
                    tx.rollback()?;
                    return Ok(());
                }
                _ => return Err(rusqlite::Error::SqliteFailure(sql_err, extra))?,
            },
            Ok(_) => {}
            Err(e) => {
                return Err(e)?;
            }
        }
        if let Some(addr) = &self.envelope.from {
            tx.execute("INSERT INTO email_addresses (account, mailbox, uid, type, name, email) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    (&mailbox.account, &mailbox.mailbox, self.envelope.uid, AddrType::From, &addr.name, &addr.email )).context("inserting email address")?;
        }
        for addr in &self.envelope.to {
            tx.execute("INSERT INTO email_addresses (account, mailbox, uid, type, name, email) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    (&mailbox.account, &mailbox.mailbox, self.envelope.uid, AddrType::To, &addr.name, &addr.email )).context("inserting email address")?;
        }
        if let Some(addr) = &self.envelope.sender {
            tx.execute("INSERT INTO email_addresses (account, mailbox, uid, type, name, email) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    (&mailbox.account, &mailbox.mailbox, self.envelope.uid, AddrType::Sender, &addr.name, &addr.email )).context("inserting email address")?;
        }
        for addr in &self.envelope.cc {
            tx.execute("INSERT INTO email_addresses (account, mailbox, uid, type, name, email) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    (&mailbox.account, &mailbox.mailbox, self.envelope.uid, AddrType::Cc, &addr.name, &addr.email )).context("inserting email address")?;
        }
        for addr in &self.envelope.bcc {
            tx.execute("INSERT INTO email_addresses (account, mailbox, uid, type, name, email) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    (&mailbox.account, &mailbox.mailbox, self.envelope.uid, AddrType::Bcc, &addr.name, &addr.email )).context("inserting email address")?;
        }

        for (name, data) in &self.attachements {
            tx.execute(
                "INSERT INTO email_attachements(account, mailbox, uid, name, content) VALUES(?1, ?2, ?3, ?4, ?5)",
                (&mailbox.account, &mailbox.mailbox, self.envelope.uid, name, data),
            )?;
        }
        tx.commit().context("committing transaction")?;
        Ok(())
    }

    pub(crate) fn drop_uids(mailbox: &Mailbox, uids: &[u32], db: &mut Connection) -> Result<()> {
        let tx = db.transaction().context("starting transaction")?;
        {
            let mut stmt =
                tx.prepare("DELETE FROM emails WHERE account = ?1 AND mailbox = ?2 AND uid = ?3")?;
            for uid in uids {
                stmt.execute((&mailbox.account, &mailbox.mailbox, uid))?;
            }
        }
        tx.commit().context("committing transaction")?;
        Ok(())
    }
}

fn parse_str(s: &[u8]) -> Box<str> {
    // TODO: sometimes base64 comes with malformed padding, so we might need to manually restore it
    let decoder = rfc2047_decoder::Decoder::new()
        .too_long_encoded_word_strategy(rfc2047_decoder::RecoverStrategy::Decode);
    match decoder.decode(s) {
        Ok(s) => s.into_boxed_str(),
        Err(e) => {
            eprintln!("{:#} {}", e, String::from_utf8_lossy(s));
            Box::from(String::from_utf8_lossy(s))
        }
    }
}

mod test {
    #[test]
    fn test_parser() {
        let s = "=?UTF-8?B?TWFudGFzIE1pa8WheXM=?=";
        println!("{:?}", rfc2047_decoder::decode(s.as_bytes()));
    }
}
