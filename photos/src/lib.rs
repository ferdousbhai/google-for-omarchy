//! Google Photos for Omarchy: a catalog of the library, and its originals
//! downloaded on demand into the Pictures folder.
//!
//! Google's public Photos API only reads what an app uploaded itself, so
//! this speaks as the phone app does ([`api`]): the library is listed once
//! and then by changes ([`sync`]) into a local SQLite catalog ([`catalog`]),
//! and an original is fetched through the item's own link and checked
//! against the SHA-1 Google lists for it ([`download`]).

pub mod api;
pub mod catalog;
pub mod cli;
pub mod config;
pub mod download;
pub mod library;
pub mod proto;
pub mod sync;
pub mod write;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The sign-in, the network or Google's answer, as google-session has
    /// it, so the command line reports it as every Google tool does.
    #[error(transparent)]
    Session(#[from] google_session::Error),
    /// What arrived is not the file Google listed.
    #[error("{0}")]
    Checksum(String),
    #[error("{0}")]
    Other(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("the catalog: {0}")]
    Db(#[from] rusqlite::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// The sign-in is gone or refused: nothing else will work until a
    /// person signs in again.
    pub fn is_sign_in(&self) -> bool {
        matches!(
            self,
            Error::Session(google_session::Error::SignedOut | google_session::Error::Rejected(_))
        )
    }

    /// The HTTP status, when the failure is one.
    pub fn http_status(&self) -> Option<u16> {
        match self {
            Error::Session(google_session::Error::Http { status, .. }) => Some(*status),
            _ => None,
        }
    }
}
