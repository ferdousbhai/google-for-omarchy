//! The one Google sign-in Google Keep and Google Photos share.
//!
//! Google has no public API for a personal account's Keep notes or Photos
//! library, so both tools speak as Google's own phone apps do. A person signs
//! in once on Google's device-setup page ([`signin`]); the page's
//! `oauth_token` cookie is exchanged for a long-lived master token, and the
//! master token for a short-lived access token per app ([`access_token`]).
//!
//! The master token acts as a phone signed in to the whole Google account.
//! It lives in the Secret Service keyring ([`secrets`]) and nowhere else:
//! never in a file, an argument, an environment variable or a log. Access
//! tokens last about an hour and are kept, mode 600, under
//! `$XDG_RUNTIME_DIR/google-session/`, which is gone at logout.
//!
//! There is no daemon: the master token does not rotate, so any number of
//! processes may read it.

pub mod auth;
pub mod cli;
pub mod secrets;
pub mod signin;

use serde::{Deserialize, Serialize};

/// The signed-in account, as the keyring holds it.
#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    pub email: String,
    pub master_token: String,
    /// The made-up phone's id: sixteen hex digits, chosen at sign-in and
    /// kept, so Google sees one device and not a new one per call.
    pub android_id: String,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account")
            .field("email", &self.email)
            .finish_non_exhaustive()
    }
}

/// Which app's access the token is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    Keep,
    Photos,
}

impl Service {
    pub fn name(self) -> &'static str {
        match self {
            Service::Keep => "keep",
            Service::Photos => "photos",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No account in the keyring.
    #[error("not signed in to Google")]
    SignedOut,
    /// Google no longer accepts the master token (the device was removed
    /// from the account, the password changed, …).
    #[error("Google ended the sign-in ({0})")]
    Rejected(String),
    #[error("the keyring is unavailable: {0}")]
    Keyring(String),
    #[error("cannot reach Google: {0}")]
    Network(String),
    #[error("Google answered {status}: {message}")]
    Http { status: u16, message: String },
    #[error("unexpected answer from Google: {0}")]
    BadResponse(String),
    /// The sign-in window could not be shown, or closed before a sign-in.
    #[error("{0}")]
    SignIn(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// The signed-in account. [`Error::SignedOut`] when there is none.
pub fn account() -> Result<Account> {
    secrets::load()?.ok_or(Error::SignedOut)
}

/// An access token for `service`, from the cache when it still has five
/// minutes to live, else fetched with the master token.
pub fn access_token(service: Service) -> Result<String> {
    let account = account()?;
    auth::access_token(&account, service)
}

/// Forgets the account: the keyring item and the cached access tokens. The
/// made-up phone stays listed under the Google account's devices until it is
/// removed there.
pub fn sign_out() -> Result<bool> {
    auth::clear_cache();
    auth::clear_rejected();
    secrets::clear()
}
