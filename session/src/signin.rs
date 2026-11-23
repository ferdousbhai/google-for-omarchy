//! The sign-in window: Google's device-setup page, in Chromium with a
//! profile of its own that is deleted afterwards. Only a person signs in;
//! nothing here types into the page.
//!
//! When the sign-in ends, the page sets an `oauth_token` cookie. It is read
//! over Chromium's DevTools protocol (the browser's cookie jar is encrypted
//! on disk) and exchanged for the master token ([`crate::auth::exchange`]).

use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::{Account, Error, Result, auth, secrets};

const PAGE: &str = "https://accounts.google.com/EmbeddedSetup";
/// How long the window waits for the person.
pub const WAIT: Duration = Duration::from_secs(30 * 60);
const POLL: Duration = Duration::from_secs(2);

fn sign_in(e: impl std::fmt::Display) -> Error {
    Error::SignIn(e.to_string())
}

/// The browser: `$GOOGLE_SESSION_BROWSER`, else Chromium as Omarchy ships it.
fn browser() -> PathBuf {
    std::env::var_os("GOOGLE_SESSION_BROWSER")
        .filter(|p| !p.is_empty())
        .map_or_else(|| PathBuf::from("chromium"), PathBuf::from)
}

/// A port nothing listens on, for the DevTools protocol on the loopback.
fn free_port() -> Result<u16> {
    Ok(TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

/// Removes the profile and the browser when dropped, however sign-in ends.
struct Window {
    child: Child,
    profile: PathBuf,
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

fn open(port: u16) -> Result<Window> {
    use std::os::unix::fs::DirBuilderExt;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
    let profile = runtime.join(format!("google-session-signin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&profile);
    std::fs::DirBuilder::new().mode(0o700).create(&profile)?;
    let child = Command::new(browser())
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg(format!("--remote-debugging-port={port}"))
        .args(["--no-first-run", "--no-default-browser-check", "--window-size=520,760"])
        .arg(format!("--app={PAGE}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            let _ = std::fs::remove_dir_all(&profile);
            sign_in(format!("cannot open the sign-in window ({}: {e})", browser().display()))
        })?;
    Ok(Window { child, profile })
}

/// The browser's DevTools WebSocket address, once it listens.
fn devtools(port: u16) -> Option<String> {
    let mut stream = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    std::io::Write::write_all(
        &mut stream,
        format!("GET /json/version HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    )
    .ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    let body = answer.split_once("\r\n\r\n")?.1;
    let v: Value = serde_json::from_str(body).ok()?;
    v.get("webSocketDebuggerUrl")?.as_str().map(str::to_string)
}

/// Google's `oauth_token` cookie, if the page has set it.
fn cookie(ws_url: &str) -> Option<String> {
    let (mut socket, _) = tungstenite::connect(ws_url).ok()?;
    socket
        .send(tungstenite::Message::Text(
            json!({"id": 1, "method": "Storage.getCookies"}).to_string(),
        ))
        .ok()?;
    loop {
        let message = socket.read().ok()?;
        let tungstenite::Message::Text(text) = message else {
            continue;
        };
        let v: Value = serde_json::from_str(&text).ok()?;
        if v.get("id") != Some(&json!(1)) {
            continue;
        }
        let _ = socket.close(None);
        return v["result"]["cookies"].as_array()?.iter().find_map(|c| {
            let google = c["domain"].as_str().is_some_and(|d| d.ends_with("google.com"));
            (google && c["name"] == "oauth_token")
                .then(|| c["value"].as_str().map(str::to_string))
                .flatten()
        });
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
    let port = free_port()?;
    let mut window = open(port)?;
    let end = Instant::now() + wait;
    let mut ws_url = None;
    let token = loop {
        if let Some(status) = window.child.try_wait()? {
            return Err(sign_in(format!(
                "the sign-in window closed before a sign-in ({status})"
            )));
        }
        if Instant::now() >= end {
            return Err(sign_in("nobody signed in before the window timed out"));
        }
        std::thread::sleep(POLL);
        if ws_url.is_none() {
            ws_url = devtools(port);
        }
        if let Some(token) = ws_url.as_deref().and_then(cookie) {
            break token;
        }
    };
    drop(window);
    let account = auth::exchange(&token, &android_id()?)?;
    auth::clear_cache();
    secrets::store(&account)?;
    Ok(account)
}
