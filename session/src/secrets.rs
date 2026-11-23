//! The account, in the Secret Service (GNOME Keyring) default collection and
//! nowhere else: one item, attributes `application=google-session`,
//! `kind=account`, labelled `Google sign-in (google-session): <email>`, its
//! secret the [`Account`] as JSON.
//!
//! The keyring is reached through libsecret's `secret-tool`, which takes the
//! secret on its standard input, so the token is never an argument.
//!
//! `GOOGLE_SESSION_TEST_SECRET_FILE` swaps the keyring for a JSON file, for
//! the tests only: they must never reach the real keyring.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::{Account, Error, Result};

const ATTRIBUTES: [&str; 4] = ["application", "google-session", "kind", "account"];

fn test_file() -> Option<PathBuf> {
    std::env::var_os("GOOGLE_SESSION_TEST_SECRET_FILE")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

fn tool() -> Command {
    Command::new("secret-tool")
}

fn keyring(e: impl std::fmt::Display) -> Error {
    Error::Keyring(e.to_string())
}

pub fn load() -> Result<Option<Account>> {
    let json = if let Some(path) = test_file() {
        match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(keyring(e)),
        }
    } else {
        let out = tool()
            .arg("lookup")
            .args(ATTRIBUTES)
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| keyring(format!("secret-tool: {e}")))?;
        // secret-tool exits 1 with nothing on stderr when there is no item.
        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return if why.is_empty() { Ok(None) } else { Err(keyring(why)) };
        }
        out.stdout
    };
    if json.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    serde_json::from_slice(&json)
        .map(Some)
        .map_err(|e| keyring(format!("the stored sign-in does not read ({e}); sign in again")))
}

pub fn store(account: &Account) -> Result<()> {
    let json = serde_json::to_vec(account).map_err(keyring)?;
    if let Some(path) = test_file() {
        return std::fs::write(path, json).map_err(keyring);
    }
    let mut child = tool()
        .arg("store")
        .arg(format!("--label=Google sign-in (google-session): {}", account.email))
        .args(ATTRIBUTES)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| keyring(format!("secret-tool: {e}")))?;
    child
        .stdin
        .take()
        .expect("stdin was piped")
        .write_all(&json)
        .map_err(keyring)?;
    let out = child.wait_with_output().map_err(keyring)?;
    if out.status.success() {
        Ok(())
    } else {
        Err(keyring(String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Whether there was an account to forget.
pub fn clear() -> Result<bool> {
    let had = load()?.is_some();
    if let Some(path) = test_file() {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(keyring(e)),
        }
        return Ok(had);
    }
    let out = tool()
        .arg("clear")
        .args(ATTRIBUTES)
        .output()
        .map_err(|e| keyring(format!("secret-tool: {e}")))?;
    if out.status.success() {
        Ok(had)
    } else {
        Err(keyring(String::from_utf8_lossy(&out.stderr).trim()))
    }
}
