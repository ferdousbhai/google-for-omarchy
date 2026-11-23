//! The one call Keep's phone app makes: `POST notes/v1/changes`.
//!
//! The same call reads and writes. The request names the version of the
//! account the client has (`targetVersion`; none on a first sync) and
//! carries the nodes the client changed; the answer carries every node
//! changed since that version, the client's own included, and the version
//! the client now has (`toVersion`). An answer marked `truncated` has more
//! behind it: the call is made again from `toVersion` until one is not.
//!
//! Ported from gkeepapi 0.17.1 (`KeepAPI.changes`, `Keep._sync_notes`).
//! `GOOGLE_KEEP_API_URL` points the call at another server, for the tests.

use std::time::Duration;

use google_session::{Error, Result, Service};
use serde_json::{Value, json};

use crate::node::{self, Ids};

const API_URL: &str = "https://www.googleapis.com/notes/v1/";
/// The variable that points [`Client`] at another server.
pub const API_URL_VAR: &str = "GOOGLE_KEEP_API_URL";
const USER_AGENT: &str = concat!("google-keep-for-omarchy/", env!("CARGO_PKG_VERSION"));
/// A sync that is still truncated after this many answers is not going to end.
const MAX_PAGES: usize = 1000;
/// How often a rate-limited call is made again, waiting twice as long each time.
const RATE_LIMIT_TRIES: u32 = 3;

fn api_url() -> String {
    let mut url = std::env::var(API_URL_VAR)
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| API_URL.to_string());
    if !url.ends_with('/') {
        url.push('/');
    }
    url
}

/// What a sync brought: the changed nodes, oldest answer first, and the
/// version to ask from next time.
#[derive(Debug, Default)]
pub struct Changes {
    pub nodes: Vec<Value>,
    pub version: String,
    /// Keep asked the client to forget what it has and start over.
    pub full_resync: bool,
}

pub struct Client {
    base: String,
    session_id: String,
    agent: ureq::Agent,
}

impl Client {
    pub fn new() -> Client {
        Client {
            base: api_url(),
            session_id: Ids::new().session(icloud_session::time::now_ms()),
            agent: ureq::AgentBuilder::new().timeout(Duration::from_secs(60)).build(),
        }
    }

    /// The request gkeepapi sends: the capabilities say which fields of a
    /// node this client can carry (colour, pin, labels, annotations,
    /// sharing, drawings, trash, indentation).
    fn request(&self, version: Option<&str>, nodes: &[Value]) -> Value {
        let mut body = json!({
            "nodes": nodes,
            "clientTimestamp": node::stamp(icloud_session::time::now_ms()),
            "requestHeader": {
                "clientSessionId": self.session_id,
                "clientPlatform": "ANDROID",
                "clientVersion": {"major": "9", "minor": "9", "build": "9", "revision": "9"},
                "capabilities": [
                    {"type": "NC"}, {"type": "PI"}, {"type": "LB"}, {"type": "AN"}, {"type": "SH"},
                    {"type": "DR"}, {"type": "TR"}, {"type": "IN"}, {"type": "SNB"}, {"type": "MI"},
                    {"type": "CO"},
                ],
            },
        });
        if let Some(version) = version {
            body["targetVersion"] = json!(version);
        }
        body
    }

    /// One POST: the answer, or the HTTP status and Keep's message for it.
    fn post(&self, token: &str, body: &str) -> Result<std::result::Result<Value, (u16, String)>> {
        let answer = self
            .agent
            .post(&format!("{}changes", self.base))
            .set("Authorization", &format!("OAuth {token}"))
            .set("Content-Type", "application/json")
            .set("User-Agent", USER_AGENT)
            .send_string(body);
        match answer {
            // Read as a stream: a first sync of a large account is larger
            // than ureq's limit on an answer read into a string.
            Ok(answer) => serde_json::from_reader(answer.into_reader())
                .map(Ok)
                .map_err(|e| Error::BadResponse(format!("Keep's answer is not JSON ({e})"))),
            Err(ureq::Error::Status(status, answer)) => {
                let message = serde_json::from_reader::<_, Value>(answer.into_reader())
                    .ok()
                    .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
                    .unwrap_or_default();
                Ok(Err((status, message)))
            }
            Err(e) => Err(Error::Network(e.to_string())),
        }
    }

    /// One call. A 401 means the cached access token ended early: it is
    /// forgotten and the call made once more with a new one. A 429 is
    /// waited out a few times, as gkeepapi does.
    fn call(&self, version: Option<&str>, nodes: &[Value]) -> Result<Value> {
        let body = self.request(version, nodes).to_string();
        let mut renewed = false;
        let mut limited = 0;
        loop {
            let token = google_session::access_token(Service::Keep)?;
            match self.post(&token, &body)? {
                Ok(v) => return Ok(v),
                Err((401, _)) if !renewed => {
                    google_session::auth::forget(Service::Keep);
                    renewed = true;
                }
                Err((401, _)) => return Err(Error::Rejected("Keep refused a new access token".to_string())),
                Err((429, _)) if limited < RATE_LIMIT_TRIES => {
                    limited += 1;
                    std::thread::sleep(Duration::from_secs(1 << limited));
                }
                Err((status, message)) => return Err(Error::Http { status, message }),
            }
        }
    }

    /// Sends `nodes` (none, to only read) and takes everything changed
    /// since `version`, following truncated answers to the end.
    pub fn changes(&self, version: Option<&str>, nodes: &[Value]) -> Result<Changes> {
        let mut out = Changes::default();
        let mut version = version.map(str::to_string);
        let mut send = nodes;
        for _ in 0..MAX_PAGES {
            let answer = self.call(version.as_deref(), send)?;
            // Sent once: the next page only reads.
            send = &[];
            if answer["forceFullResync"].as_bool() == Some(true) {
                out.full_resync = true;
                return Ok(out);
            }
            match &answer["nodes"] {
                Value::Array(nodes) => out.nodes.extend(nodes.iter().cloned()),
                Value::Null => {}
                other => return Err(Error::BadResponse(format!("Keep's `nodes` is not a list: {other}"))),
            }
            let to = answer["toVersion"]
                .as_str()
                .ok_or_else(|| Error::BadResponse("Keep's answer has no `toVersion`".to_string()))?;
            version = Some(to.to_string());
            out.version = to.to_string();
            if answer["truncated"].as_bool() != Some(true) {
                return Ok(out);
            }
        }
        Err(Error::BadResponse(format!(
            "Keep's answer was still truncated after {MAX_PAGES} calls"
        )))
    }
}

impl Default for Client {
    fn default() -> Self {
        Client::new()
    }
}
