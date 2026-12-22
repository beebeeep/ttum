use std::fs;

use anyhow::{Context, Result};
use rusqlite::Connection;
use tracing::debug;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt};
use ttum::app::App;

fn init_db(file: &str) -> Result<Connection> {
    let conn = Connection::open(file)?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .context("enabling FKs")?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS accounts(
            name TEXT,
            email TEXT,
            imap_host TEXT,
            imap_port INTEGER,
            imap_login TEXT,
            imap_password TEXT,
            imap_starttls INTEGER,
            smtp_host TEXT DEFAULT NULL,
            smtp_port INTEGER DEFAULT NULL,
            smtp_login TEXT DEFAULT NULL,
            smtp_password TEXT DEFAULT NULL,
            smtp_starttls INTEGER DEFAULT NULL,
         PRIMARY KEY(name))",
        (),
    )?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS mailboxes(name TEXT, account TEXT, hidden INTEGER DEFAULT 0, uid_validity INTEGER DEFAULT 1, highest_mod_seq INTEGER DEFAULT 1, PRIMARY KEY(account, name))",
        (),
    )?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS emails(
            account TEXT, mailbox TEXT, uid INTEGER, message_id TEXT,
            timestamp INTEGER, internal_timestamp INTEGER,
            subject TEXT, in_reply_to TEXT,
            seen INTEGER,
            body TEXT,
            PRIMARY KEY (account, mailbox, uid)
        )
        ",
        (),
    )?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS email_addresses(
            id INTEGER PRIMARY KEY,
            account TEXT, mailbox TEXT, uid INTEGER,
            type INTEGER,                 -- from, to, sender, cc, bcc
            name TEXT, email TEXT,
            FOREIGN KEY (account, mailbox, uid) REFERENCES emails(account, mailbox, uid) ON DELETE CASCADE
        )",
        (),
    )?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS email_attachements(
            id INTEGER PRIMARY KEY,
            account TEXT, mailbox TEXT, uid INTEGER, name TEXT,
            attachement_type TEXT,
            content BLOB,
            FOREIGN KEY (account, mailbox, uid) REFERENCES emails(account, mailbox, uid) ON DELETE CASCADE
        )
        ",
        (),
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_email_message_id ON emails(account, mailbox, uid, message_id)",
        (),
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_email_ts ON emails(account, mailbox, timestamp)",
        (),
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_email_attachement ON email_attachements(account, mailbox, uid, name)",
        (),
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_email_address_uid ON email_addresses (type, account, mailbox, uid)",
        (),
    )?;
    Ok(conn)
}

fn main() -> Result<()> {
    let layer = tracing_subscriber::fmt::layer()
        .compact()
        .with_ansi(false)
        .with_writer(
            fs::OpenOptions::new()
                .truncate(true)
                .create(true)
                .write(true)
                .open("ttum.log")?,
        );
    let filter = EnvFilter::from_default_env();
    // .parse(format!("info,ttum={}", "debug"))
    // .parse("")
    // .context("setting up logger")?;
    let subscriber = tracing_subscriber::registry().with(layer).with(filter);
    tracing::subscriber::set_global_default(subscriber).context("setting up logger")?;
    let db = init_db("ttum.db").context("initializing database")?;
    let matches = clap::Command::new("ttum mail client")
        .arg(
            clap::Arg::new("update-mailboxes")
                .short('m')
                .action(clap::ArgAction::SetTrue),
        )
        .get_matches();
    let app = App::load(db, matches.get_flag("update-mailboxes"))?;
    debug!("starting ttum");
    let r = app.run();
    ratatui::restore();
    if let Err(e) = r {
        eprintln!("got error: {e:#}");
    }
    Ok(())
}
