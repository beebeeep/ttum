pub mod app;
pub(crate) mod color_scheme;
pub(crate) mod compose_widget;
pub(crate) mod content_widget;
pub(crate) mod emails_widget;
pub(crate) mod imap;
pub(crate) mod mail;
pub(crate) mod mailboxes_widget;
pub(crate) mod model;
pub(crate) mod util;
pub(crate) mod widgets;

pub(crate) const APP: &'static str = env!("CARGO_PKG_NAME");
pub(crate) const VERSION: &'static str = env!("CARGO_PKG_VERSION");
