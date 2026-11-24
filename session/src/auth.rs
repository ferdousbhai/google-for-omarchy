//! The two exchanges with Google's Android sign-in endpoint: the sign-in
//! page's cookie for a master token ([`exchange`]), and the master token for
//! an app's access token ([`access_token`]).
//!
//! Both are a form POST answered with `key=value` lines. A refusal is HTTP
//! 403 with an `Error=` line (`BadAuthentication`, `NeedsBrowser`, …).
//!
//! `GOOGLE_SESSION_AUTH_URL` points both at another server, for the tests.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{Account, Error, Result, Service};

const AUTH_URL: &str = "https://android.clients.google.com/auth";
const USER_AGENT: &str = "GoogleAuth/1.4";
const PLAY_SERVICES: &str = "240913000";
/// Google Play services' signing certificate, which the exchange and Keep name.
const GMS_SIG: &str = "38918a453d07199354f8b19af05ec6562ced5788";
/// The Google Photos app's.
const PHOTOS_SIG: &str = "24bb24c05e47e0aefa68a58a766179d9b613a600";
/// A cached token is used until this close to its end.
const MARGIN: Duration = Duration::from_secs(300);

fn auth_url() -> String {
    std::env::var("GOOGLE_SESSION_AUTH_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| AUTH_URL.to_string())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The `key=value` lines of an answer.
fn parse(body: &str) -> Vec<(&str, &str)> {
    body.lines().filter_map(|line| line.split_once('=')).collect()
}

fn field<'a>(fields: &[(&'a str, &'a str)], key: &str) -> Option<&'a str> {
    fields.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

fn post(form: &[(&str, &str)]) -> Result<String> {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form)
        .finish();
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(30)).build();
    let answer = agent
        .post(&auth_url())
        .set("Accept-Encoding", "identity")
        .set("Content-Type", "application/x-www-form-urlencoded")
        .set("User-Agent", USER_AGENT)
        .send_string(&body);
    match answer {
        Ok(r) => r.into_string().map_err(|e| Error::Network(e.to_string())),
        Err(ureq::Error::Status(status, r)) => {
            let text = r.into_string().unwrap_or_default();
            let why = field(&parse(&text), "Error").unwrap_or("").to_string();
            if status == 403 || status == 401 {
                Err(Error::Rejected(if why.is_empty() {
                    format!("HTTP {status}")
                } else {
                    why
                }))
            } else {
                Err(Error::Http { status, message: why })
            }
        }
        Err(e) => Err(Error::Network(e.to_string())),
    }
}

/// The master token for the sign-in page's `oauth_token` cookie, with the
/// account's address as Google gives it.
pub fn exchange(oauth_token: &str, android_id: &str) -> Result<Account> {
    let text = post(&[
        ("accountType", "HOSTED_OR_GOOGLE"),
        // Google reads the account from the token; the field must be there.
        ("Email", "oauth-token@example.com"),
        ("has_permission", "1"),
        ("add_account", "1"),
        ("ACCESS_TOKEN", "1"),
        ("Token", oauth_token),
        ("service", "ac2dm"),
        ("source", "android"),
        ("androidId", android_id),
        ("device_country", "us"),
        ("operatorCountry", "us"),
        ("lang", "en"),
        ("sdk_version", "17"),
        ("google_play_services_version", PLAY_SERVICES),
        ("client_sig", GMS_SIG),
        ("callerSig", GMS_SIG),
        ("droidguard_results", "dummy123"),
    ])?;
    let fields = parse(&text);
    let token = field(&fields, "Token").ok_or_else(|| Error::BadResponse("no master token".into()))?;
    Ok(Account {
        email: field(&fields, "Email").unwrap_or_default().to_string(),
        master_token: token.to_string(),
        android_id: android_id.to_string(),
    })
}

#[derive(Serialize, Deserialize)]
struct Cached {
    email: String,
    token: String,
    /// Seconds since the epoch.
    expires: u64,
}

fn cache_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("google-session"))
}

fn cached(account: &Account, service: Service) -> Option<String> {
    let bytes = std::fs::read(cache_dir()?.join(format!("{}.json", service.name()))).ok()?;
    let c: Cached = serde_json::from_slice(&bytes).ok()?;
    (c.email == account.email && c.expires > now() + MARGIN.as_secs()).then_some(c.token)
}

fn remember(account: &Account, service: Service, token: &str, expires: u64) {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let Some(dir) = cache_dir() else { return };
    if std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .is_err()
    {
        return;
    }
    let c = Cached {
        email: account.email.clone(),
        token: token.to_string(),
        expires,
    };
    let Ok(json) = serde_json::to_vec(&c) else { return };
    // A new file under another name, then a rename: a reader never sees half.
    let tmp = dir.join(format!(".{}.{}.tmp", service.name(), std::process::id()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| std::io::Write::write_all(&mut f, &json));
    if written.is_ok() {
        let _ = std::fs::rename(&tmp, dir.join(format!("{}.json", service.name())));
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Forgets the cached access tokens.
pub fn clear_cache() {
    if let Some(dir) = cache_dir() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Forgets one service's cached token: call it when Google answers 401 to a
/// token this module handed out, then ask again.
pub fn forget(service: Service) {
    if let Some(dir) = cache_dir() {
        let _ = std::fs::remove_file(dir.join(format!("{}.json", service.name())));
    }
}

pub fn access_token(account: &Account, service: Service) -> Result<String> {
    if let Some(token) = cached(account, service) {
        return Ok(token);
    }
    match fetch(account, service) {
        Ok((token, expires)) => {
            set_rejected(account, false);
            remember(account, service, &token, expires);
            Ok(token)
        }
        Err(e) => {
            if matches!(e, Error::Rejected(_)) {
                set_rejected(account, true);
            }
            Err(e)
        }
    }
}

/// Where it is noted that Google refused the master token, so that `status`
/// can say so without asking Google: `$XDG_STATE_HOME/google-session/rejected`,
/// holding the account's address and nothing secret.
fn rejected_file() -> Option<PathBuf> {
    // Under the tests' stand-in for the keyring, beside it: never the real state directory.
    if let Some(secret) = std::env::var_os("GOOGLE_SESSION_TEST_SECRET_FILE").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(secret).with_extension("rejected"));
    }
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))?;
    Some(state.join("google-session").join("rejected"))
}

fn set_rejected(account: &Account, rejected: bool) {
    let Some(file) = rejected_file() else { return };
    if rejected {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&file, &account.email);
    } else {
        let _ = std::fs::remove_file(&file);
    }
}

/// Whether Google refused this account's master token the last time it was
/// used. A new sign-in, a sign-out or a token Google accepts clears it.
pub fn rejected(account: &Account) -> bool {
    rejected_file()
        .and_then(|file| std::fs::read_to_string(file).ok())
        .is_some_and(|email| email.trim() == account.email)
}

/// Forgets the note [`rejected`] reads.
pub fn clear_rejected() {
    if let Some(file) = rejected_file() {
        let _ = std::fs::remove_file(file);
    }
}

/// A new access token and when it ends.
fn fetch(account: &Account, service: Service) -> Result<(String, u64)> {
    let text = match service {
        Service::Keep => post(&[
            ("accountType", "HOSTED_OR_GOOGLE"),
            ("Email", &account.email),
            ("has_permission", "1"),
            ("EncryptedPasswd", &account.master_token),
            (
                "service",
                "oauth2:https://www.googleapis.com/auth/memento https://www.googleapis.com/auth/reminders",
            ),
            ("source", "android"),
            ("androidId", &account.android_id),
            ("app", "com.google.android.keep"),
            ("client_sig", GMS_SIG),
            ("device_country", "us"),
            ("operatorCountry", "us"),
            ("lang", "en"),
            ("sdk_version", "17"),
            ("google_play_services_version", PLAY_SERVICES),
        ])?,
        Service::Photos => post(&[
            ("androidId", &account.android_id),
            ("app", "com.google.android.apps.photos"),
            ("client_sig", PHOTOS_SIG),
            ("callerPkg", "com.google.android.apps.photos"),
            ("callerSig", PHOTOS_SIG),
            ("device_country", "us"),
            ("Email", &account.email),
            ("google_play_services_version", PLAY_SERVICES),
            ("lang", "en_US"),
            ("oauth2_foreground", "1"),
            ("sdk_version", "33"),
            (
                "service",
                "oauth2:openid https://www.googleapis.com/auth/mobileapps.native https://www.googleapis.com/auth/photos.native",
            ),
            ("Token", &account.master_token),
        ])?,
    };
    let fields = parse(&text);
    let token = field(&fields, "Auth").ok_or_else(|| {
        Error::BadResponse(format!(
            "no access token ({})",
            field(&fields, "Error").unwrap_or("no Auth line")
        ))
    })?;
    let expires = field(&fields, "Expiry")
        .and_then(|e| e.parse().ok())
        .unwrap_or_else(|| now() + 3000);
    Ok((token.to_string(), expires))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answer_lines_split_at_the_first_equals() {
        let fields = parse("Auth=ya29.a=b\nExpiry=17\nnoise\n");
        assert_eq!(field(&fields, "Auth"), Some("ya29.a=b"));
        assert_eq!(field(&fields, "Expiry"), Some("17"));
        assert_eq!(field(&fields, "noise"), None);
    }
}
