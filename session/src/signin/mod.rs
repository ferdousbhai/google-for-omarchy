//! The sign-in window: Google's device-setup page in a Chromium-family
//! browser, in a private window with a profile of its own that is deleted
//! afterwards ([`browser`]). Only a person signs in; nothing here types into
//! the page.
//!
//! When the sign-in ends, the page sets an `oauth_token` cookie. It is read
//! over the browser's DevTools protocol, on pipes only this process holds,
//! and exchanged for the master token ([`crate::auth::exchange`]).

pub mod browser;

use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::{Account, Error, Result, auth, secrets};
use browser::{Browser, Display, Failure, Launch, Next};

const PAGE: &str = "https://accounts.google.com/EmbeddedSetup";
const COOKIE: &str = "oauth_token";
/// How long the window waits for the person.
pub const WAIT: Duration = Duration::from_secs(30 * 60);
/// How often the cookie is looked for.
const POLL: Duration = Duration::from_secs(1);
/// How long the browser may take to show its window.
const START: Duration = Duration::from_secs(30);
const CLOSED: &str = "the sign-in window closed before a sign-in";

fn sign_in(e: impl std::fmt::Display) -> Error {
    Error::SignIn(e.to_string())
}

fn failed(e: Failure) -> Error {
    match e {
        Failure::Gone => sign_in(CLOSED),
        Failure::Refused(e) => sign_in(e),
    }
}

/// Where a person signs in, and whose cookie says they have.
pub struct Site {
    /// The page the window shows.
    pub page: String,
    /// The domain whose `oauth_token` cookie is the sign-in's: its own, or one under it.
    pub domain: String,
}

impl Site {
    pub fn google() -> Site {
        Site {
            page: PAGE.into(),
            domain: "google.com".into(),
        }
    }

    /// Whether a cookie's domain (`.google.com`, `accounts.google.com`) is this site's.
    fn owns(&self, domain: &str) -> bool {
        let domain = domain.trim_start_matches('.');
        domain == self.domain || domain.strip_suffix(&self.domain).is_some_and(|sub| sub.ends_with('.'))
    }

    /// The sign-in's cookie among the browser's, if the page has set it.
    fn token(&self, cookies: &Value) -> Option<String> {
        cookies.as_array()?.iter().find_map(|c| {
            (c["name"] == COOKIE && self.owns(c["domain"].as_str()?))
                .then(|| c["value"].as_str().map(str::to_owned))
                .flatten()
                .filter(|value| !value.is_empty())
        })
    }
}

/// How the window is shown.
pub struct Options {
    /// `$GOOGLE_SESSION_BROWSER`; `None` is the first of [`browser::FAMILY`] installed.
    pub browser: Option<PathBuf>,
    /// Where the window's private directory is made (`$XDG_RUNTIME_DIR`).
    pub runtime: PathBuf,
    pub display: Display,
    /// How long the window waits for the person.
    pub wait: Duration,
}

impl Options {
    pub fn from_env(wait: Duration) -> Options {
        Options {
            browser: std::env::var_os("GOOGLE_SESSION_BROWSER")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from),
            runtime: std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from),
            display: Display::Window,
            wait,
        }
    }
}

/// Finds the browser's one window, makes sure it is a private one on no
/// port, and loads the sign-in page in it. Returns the window's protocol
/// session (its cookies are asked for there) and the id of the load's answer.
fn open(browser: &mut Browser, site: &Site) -> Result<(String, u64)> {
    let end = Instant::now() + START;
    let window = loop {
        let targets = browser.call(None, "Target.getTargets", json!({})).map_err(failed)?;
        let page = targets["targetInfos"]
            .as_array()
            .and_then(|all| all.iter().find(|t| t["type"] == "page"));
        if let Some(page) = page {
            break page.clone();
        }
        if Instant::now() >= end {
            return Err(sign_in("the browser showed no window"));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    // A private window, or nothing: an ordinary one would write the session into its profile
    // and run the profile's extensions on Google's page.
    let contexts = browser
        .call(None, "Target.getBrowserContexts", json!({}))
        .map_err(failed)?;
    let context = window["browserContextId"].as_str().unwrap_or_default();
    let ordinary = contexts["defaultBrowserContextId"].as_str().unwrap_or_default();
    if context.is_empty() || ordinary.is_empty() || context == ordinary {
        return Err(sign_in(
            "the browser did not open a private window; not signing in with it",
        ));
    }
    let attached = browser
        .call(
            None,
            "Target.attachToTarget",
            json!({"targetId": window["targetId"], "flatten": true}),
        )
        .map_err(failed)?;
    let session = attached["sessionId"].as_str().unwrap_or_default();
    browser.refuse_listening().map_err(sign_in)?;
    // Not waited for: the answer comes when the page has begun to load, however slow the network.
    let load = browser
        .send(Some(session), "Page.navigate", json!({"url": site.page}))
        .ok_or_else(|| sign_in(CLOSED))?;
    Ok((session.to_owned(), load))
}

/// Shows the sign-in window and waits for the person to sign in. Returns
/// the `oauth_token` the page then sets, which nothing but
/// [`auth::exchange`] should be given.
pub fn capture(site: &Site, opts: &Options) -> Result<String> {
    let end = Instant::now() + opts.wait;
    let mut browser = Browser::launch(&Launch {
        program: opts.browser.as_deref(),
        runtime: &opts.runtime,
        display: opts.display,
        size: (520, 760),
    })
    .map_err(sign_in)?;
    let (window, load) = open(&mut browser, site)?;
    loop {
        let tick = Instant::now() + POLL;
        loop {
            match browser.next(tick.saturating_duration_since(Instant::now())) {
                Next::Message(m) if m["id"].as_u64() == Some(load) => {
                    let error = m["error"]["message"].as_str().or(m["result"]["errorText"].as_str());
                    if let Some(error) = error {
                        return Err(Error::Network(format!("the sign-in page did not load ({error})")));
                    }
                }
                Next::Message(_) => {}
                Next::Idle => break,
                Next::Gone => return Err(sign_in(CLOSED)),
            }
        }
        // The session is taken from a browser on no port, or not at all.
        browser.refuse_listening().map_err(sign_in)?;
        let jar = browser
            .call(Some(&window), "Network.getAllCookies", json!({}))
            .map_err(failed)?;
        if let Some(token) = site.token(&jar["cookies"]) {
            return Ok(token);
        }
        if Instant::now() >= end {
            return Err(sign_in("nobody signed in before the window timed out"));
        }
    }
}

fn android_id() -> Result<String> {
    let mut bytes = [0u8; 8];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Shows the window, waits for the person to sign in (up to `wait`), and
/// stores the account in the keyring.
pub fn run(wait: Duration) -> Result<Account> {
    let token = capture(&Site::google(), &Options::from_env(wait))?;
    let account = auth::exchange(&token, &android_id()?)?;
    auth::clear_cache();
    auth::clear_rejected();
    secrets::store(&account)?;
    Ok(account)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cookie_is_google_s_own() {
        let site = Site::google();
        for domain in [
            "google.com",
            ".google.com",
            "accounts.google.com",
            ".accounts.google.com",
        ] {
            assert!(site.owns(domain), "{domain}");
        }
        for domain in ["notgoogle.com", "google.com.example.org", "example.com", "com", ""] {
            assert!(!site.owns(domain), "{domain}");
        }
        let jar = json!([
            {"name": "oauth_token", "value": "elsewhere", "domain": "notgoogle.com"},
            {"name": "SID", "value": "another", "domain": ".google.com"},
            {"name": "oauth_token", "value": "", "domain": "accounts.google.com"},
            {"name": "oauth_token", "value": "made-up", "domain": "accounts.google.com"},
        ]);
        assert_eq!(site.token(&jar).as_deref(), Some("made-up"));
        assert_eq!(site.token(&json!([jar[0], jar[1], jar[2]])), None);
        assert_eq!(site.token(&Value::Null), None);
    }
}
