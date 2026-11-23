//! The calls to Google, made as the Photos phone app makes them.
//!
//! The listing is one endpoint asked three ways (gpmc's `get_library_state`,
//! `get_library_page_init` and `get_library_page`). Each request is a large
//! fixed protobuf naming every field the app wants back, with one or two
//! tokens in it. The three bodies in `requests/` are the exact bytes gpmc
//! 0.9.0 sends with empty tokens; [`with_tokens`] puts the tokens in, and a
//! test holds the result to gpmc's bytes.
//!
//! An original is not fetched through the app's download call, which answers
//! 404 for an item in the trash, but through the item's own link: `=d` after
//! it is the original photo, `=dv` the original video, both only with the
//! access token.
//!
//! Three variables point the calls at another server, for the tests:
//! `GOOGLE_PHOTOS_API_URL` (the listing and the other app calls),
//! `GOOGLE_PHOTOS_DOWNLOAD_URL` (replaces the scheme and host of every item
//! link) and `GOOGLE_PHOTOS_UPLOAD_URL` (the upload endpoint).

use std::io::Read;
use std::time::Duration;

use google_session::{Error as SessionError, Service};

use crate::proto::{Message, Value, Writer};
use crate::{Error, Result};

const API_URL: &str = "https://photosdata-pa.googleapis.com";
const UPLOAD_URL: &str = "https://photos.googleapis.com";
/// The hosts an item's link may name: the access token goes nowhere else.
const CONTENT_HOST: &str = ".googleusercontent.com";

const LISTING_PATH: &str = "/6439526531001121323/18047484249733410717";

/// The phone app's version, which the user agent and some requests name.
pub const CLIENT_VERSION: u64 = 49_029_607;
pub const ANDROID_API: u64 = 28;
const USER_AGENT: &str = "com.google.android.apps.photos/49029607 (Linux; U; Android 9; en_US; Pixel XL; \
    Build/PQ2A.190205.001; Cronet/127.0.6510.5) (gzip)";
const LANGUAGE: &str = "en_US";

const LIBRARY_STATE: &[u8] = include_bytes!("requests/library_state.bin");
const LIBRARY_PAGE_INIT: &[u8] = include_bytes!("requests/library_page_init.bin");
const LIBRARY_PAGE: &[u8] = include_bytes!("requests/library_page.bin");

/// No answer of the listing is anywhere near this; a body that is has gone wrong.
const ANSWER_LIMIT: u64 = 1 << 30;

fn env_url(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|u| u.trim_end_matches('/').to_string())
        .filter(|u| !u.is_empty())
}

/// `template` with its tokens set: field 4 (the resume token) and field 6
/// (the sync token) of the message in field 1. A token the template has no
/// field for is not sent, and every other byte stays as it is.
fn with_tokens(template: &[u8], resume_token: Option<&str>, sync_token: Option<&str>) -> Vec<u8> {
    let top = Message::parse(template).expect("the request template is a message");
    let mut out = Writer::default();
    for field in top.fields() {
        match field.value {
            Value::Bytes(inner) if field.number == 1 => {
                let inner = Message::parse(inner).expect("the request template's field 1 is a message");
                out.message(1, |w| {
                    for f in inner.fields() {
                        match (f.number, resume_token, sync_token) {
                            (4, Some(token), _) | (6, _, Some(token)) => w.string(f.number, token),
                            _ => w.field(f),
                        };
                    }
                });
            }
            _ => {
                out.field(field);
            }
        }
    }
    out.finish()
}

/// The first listing (an empty token: everything) or what changed since `sync_token`.
pub fn library_state_body(sync_token: &str) -> Vec<u8> {
    with_tokens(LIBRARY_STATE, None, Some(sync_token))
}

/// A further page of the first listing.
pub fn library_page_init_body(resume_token: &str) -> Vec<u8> {
    with_tokens(LIBRARY_PAGE_INIT, Some(resume_token), None)
}

/// A further page of the changes since `sync_token`.
pub fn library_page_body(resume_token: &str, sync_token: &str) -> Vec<u8> {
    with_tokens(LIBRARY_PAGE, Some(resume_token), Some(sync_token))
}

/// The readable start of an error body, for the message.
fn brief(body: &[u8]) -> String {
    let text: String = String::from_utf8_lossy(body)
        .chars()
        .map(|c| if c.is_control() || c == '\u{fffd}' { ' ' } else { c })
        .collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    text.chars().take(200).collect()
}

/// The whole body of an answer.
pub(crate) fn read_answer(response: ureq::Response) -> Result<Vec<u8>> {
    let mut answer = Vec::new();
    response
        .into_reader()
        .take(ANSWER_LIMIT)
        .read_to_end(&mut answer)
        .map_err(network)?;
    Ok(answer)
}

fn network(e: impl std::fmt::Display) -> Error {
    Error::Session(SessionError::Network(e.to_string()))
}

/// The item link with `GOOGLE_PHOTOS_DOWNLOAD_URL` in place of its scheme
/// and host, or as it is when it names one of Google's content hosts.
fn content_url(remote_url: &str, base: Option<&str>) -> Result<String> {
    let refused = || Error::Other("Google lists a link for this item that is not on its content hosts".into());
    if remote_url.is_empty() {
        return Err(Error::Other("Google lists no link to this item's original".to_string()));
    }
    let rest = remote_url.strip_prefix("https://").ok_or_else(refused)?;
    let (host, path) = rest.split_once('/').ok_or_else(refused)?;
    match base {
        Some(base) => Ok(format!("{base}/{path}")),
        None if host.ends_with(CONTENT_HOST) && !host.contains(['@', ':']) => Ok(remote_url.to_string()),
        None => Err(refused()),
    }
}

/// What a request carries.
#[derive(Clone, Copy)]
pub(crate) enum Body<'a> {
    None,
    Bytes(&'a [u8]),
    /// A file, streamed from disk.
    File(&'a std::path::Path),
}

pub struct Api {
    agent: ureq::Agent,
    api_url: String,
    upload_url: String,
    download_url: Option<String>,
}

impl Default for Api {
    fn default() -> Self {
        Self::new()
    }
}

impl Api {
    pub fn new() -> Api {
        Api {
            // No limit on a whole answer: a video takes as long as it takes.
            // A connection that goes quiet for a minute is given up.
            agent: ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(30))
                .timeout_read(Duration::from_secs(60))
                .timeout_write(Duration::from_secs(60))
                .user_agent(USER_AGENT)
                .build(),
            api_url: env_url("GOOGLE_PHOTOS_API_URL").unwrap_or_else(|| API_URL.to_string()),
            upload_url: env_url("GOOGLE_PHOTOS_UPLOAD_URL").unwrap_or_else(|| UPLOAD_URL.to_string()),
            download_url: env_url("GOOGLE_PHOTOS_DOWNLOAD_URL"),
        }
    }

    pub(crate) fn api_url(&self) -> &str {
        &self.api_url
    }

    pub(crate) fn upload_url(&self) -> &str {
        &self.upload_url
    }

    /// Sends what `request` builds, with the access token. A 401 means the
    /// cached token ended early: it is forgotten and the request sent once
    /// more with a new one. A gateway error (502 to 504) is tried twice more.
    pub(crate) fn send(&self, request: impl Fn(&ureq::Agent) -> ureq::Request, body: Body) -> Result<ureq::Response> {
        let mut renewed = false;
        let mut waited = 0;
        loop {
            let token = google_session::access_token(Service::Photos)?;
            let request = request(&self.agent)
                .set("Accept-Language", LANGUAGE)
                .set("Authorization", &format!("Bearer {token}"));
            let answer = match body {
                Body::None => request.call(),
                Body::Bytes(bytes) => request.send_bytes(bytes),
                // Opened anew for every attempt, and sent with its length
                // rather than in chunks.
                Body::File(path) => {
                    let file = std::fs::File::open(path)?;
                    let length = file.metadata()?.len();
                    request.set("Content-Length", &length.to_string()).send(file)
                }
            };
            match answer {
                Ok(response) => return Ok(response),
                Err(ureq::Error::Status(401, _)) if !renewed => {
                    google_session::auth::forget(Service::Photos);
                    renewed = true;
                }
                Err(ureq::Error::Status(401, _)) => {
                    google_session::auth::forget(Service::Photos);
                    return Err(SessionError::Rejected("Google Photos refused a new access token".into()).into());
                }
                Err(ureq::Error::Status(502..=504, _)) if waited < 2 => {
                    waited += 1;
                    std::thread::sleep(Duration::from_secs(waited));
                }
                Err(ureq::Error::Status(status, response)) => {
                    let mut body = Vec::new();
                    let _ = response.into_reader().take(4096).read_to_end(&mut body);
                    return Err(SessionError::Http {
                        status,
                        message: brief(&body),
                    }
                    .into());
                }
                Err(e) => return Err(network(e)),
            }
        }
    }

    /// POSTs a protobuf to one of the app's calls and returns the answer's bytes.
    pub(crate) fn call(&self, url: &str, body: &[u8], extension_headers: bool) -> Result<Vec<u8>> {
        let response = self.send(
            |agent| {
                let request = agent.post(url).set("Content-Type", "application/x-protobuf");
                if extension_headers {
                    // What the app sends with these calls, as gpmc recorded it.
                    request
                        .set("x-goog-ext-173412678-bin", "CgcIAhClARgC")
                        .set("x-goog-ext-174067345-bin", "CgIIAg==")
                } else {
                    request
                }
            },
            Body::Bytes(body),
        )?;
        read_answer(response)
    }

    fn listing(&self, body: &[u8]) -> Result<Vec<u8>> {
        self.call(&format!("{}{LISTING_PATH}", self.api_url), body, true)
    }

    pub fn library_state(&self, sync_token: &str) -> Result<Vec<u8>> {
        self.listing(&library_state_body(sync_token))
    }

    pub fn library_page_init(&self, resume_token: &str) -> Result<Vec<u8>> {
        self.listing(&library_page_init_body(resume_token))
    }

    pub fn library_page(&self, resume_token: &str, sync_token: &str) -> Result<Vec<u8>> {
        self.listing(&library_page_body(resume_token, sync_token))
    }

    /// Streams an item's original to `sink`, a block at a time, and returns
    /// how many bytes came.
    pub fn download(
        &self,
        remote_url: &str,
        video: bool,
        sink: &mut dyn FnMut(&[u8]) -> std::io::Result<()>,
    ) -> Result<u64> {
        // On a video `=d` is only a JPEG poster.
        let suffix = if video { "=dv" } else { "=d" };
        let url = format!("{}{suffix}", content_url(remote_url, self.download_url.as_deref())?);
        // The bytes as stored: nothing may be re-encoded on the way.
        let response = self.send(|agent| agent.get(&url).set("Accept-Encoding", "identity"), Body::None)?;
        let mut reader = response.into_reader();
        let mut block = vec![0u8; 1 << 16];
        let mut total = 0u64;
        loop {
            let n = match reader.read(&mut block) {
                Ok(0) => return Ok(total),
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(network(e)),
            };
            sink(&block[..n])?;
            total += n as u64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What gpmc 0.9.0's `encode_message` produced for the same tokens
    /// (captured offline; the fixtures are its request bodies, byte for byte).
    const STATE: &[u8] = include_bytes!("../tests/fixtures/gpmc/state_token.bin");
    const PAGE_INIT: &[u8] = include_bytes!("../tests/fixtures/gpmc/page_init_token.bin");
    const PAGE: &[u8] = include_bytes!("../tests/fixtures/gpmc/page_token.bin");
    const PAGE_LONG: &[u8] = include_bytes!("../tests/fixtures/gpmc/page_long.bin");

    #[test]
    fn request_bodies_are_gpmcs_byte_for_byte() {
        assert_eq!(library_state_body(""), LIBRARY_STATE);
        assert_eq!(library_state_body("SYNC-TOKEN-A"), STATE);
        assert_eq!(library_page_init_body(""), LIBRARY_PAGE_INIT);
        assert_eq!(library_page_init_body("RESUME-TOKEN-B"), PAGE_INIT);
        assert_eq!(library_page_body("", ""), LIBRARY_PAGE);
        assert_eq!(library_page_body("RESUME-TOKEN-C", "SYNC-TOKEN-D"), PAGE);
        // Tokens long enough to lengthen every enclosing length.
        let long = "L".repeat(300);
        assert_eq!(library_page_body(&long, &long), PAGE_LONG);
    }

    #[test]
    fn each_request_carries_only_its_own_tokens() {
        let tokens = |body: &[u8]| {
            let top = Message::parse(body).unwrap();
            let inner = top.message(1).unwrap();
            (inner.string(4), inner.string(6))
        };
        assert_eq!(tokens(&library_state_body("s")), (None, Some("s".into())));
        assert_eq!(tokens(&library_page_init_body("r")), (Some("r".into()), None));
        assert_eq!(
            tokens(&library_page_body("r", "s")),
            (Some("r".into()), Some("s".into()))
        );
    }

    #[test]
    fn the_token_only_goes_to_googles_content_hosts() {
        let ok = "https://lh3.googleusercontent.com/abc/def";
        assert_eq!(content_url(ok, None).unwrap(), ok);
        assert_eq!(
            content_url(ok, Some("http://127.0.0.1:9")).unwrap(),
            "http://127.0.0.1:9/abc/def"
        );
        for bad in [
            "",
            "http://lh3.googleusercontent.com/abc",
            "https://example.com/abc",
            "https://googleusercontent.com.example.com/abc",
            "https://lh3.googleusercontent.com@example.com/abc",
            "https://lh3.googleusercontent.com",
        ] {
            assert!(content_url(bad, None).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_error_body_is_cut_to_one_readable_line() {
        assert_eq!(brief(b"\x08\x05\x12\x0bNot  found\n\xff"), "Not found");
        assert_eq!(brief(&[b'a'; 500]).len(), 200);
    }
}
