//! A stand-in for Google, for the command-line tests: the sign-in endpoint,
//! the library listing (first listing, paging, changes by sync token), the
//! item links, and the upload and trash calls. Its library is made up.
//!
//! Tokens are readable on purpose: `sync:<n>` is the state after change
//! `n`, `init:<n>:<offset>` a page of the first listing, and
//! `delta:<n>:<offset>` a page of the changes since `n`. A token of one kind
//! sent where another belongs is answered 400, so the tests notice a client
//! that mixes the calls up.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use google_photos::library::key_of_sha1;
use google_photos::proto::{Message, Writer};
use sha1::{Digest, Sha1};
use tiny_http::{Header, Method, Request, Response, Server};

const LISTING: &str = "/6439526531001121323/18047484249733410717";
const FIND_BY_HASH: &str = "/6439526531001121323/5084965799730810217";
const COMMIT_UPLOAD: &str = "/6439526531001121323/16538846908252377752";
const MOVE_TO_TRASH: &str = "/6439526531001121323/17490284929287180316";
const UPLOAD: &str = "/data/upload/uploadmedia/interactive";

pub fn sha1(bytes: &[u8]) -> [u8; 20] {
    Sha1::digest(bytes).into()
}

/// One made-up photo or video.
#[derive(Debug, Clone)]
pub struct Media {
    pub key: String,
    pub name: String,
    pub bytes: Vec<u8>,
    pub video: bool,
    /// Unix milliseconds.
    pub taken: i64,
    pub trashed: bool,
    pub favorite: bool,
    pub archived: bool,
    pub place: Option<String>,
    /// List it without a dedup key or hash.
    pub no_hash: bool,
}

impl Media {
    pub fn photo(key: &str, name: &str, taken: i64) -> Media {
        Media {
            key: key.into(),
            name: name.into(),
            bytes: format!("original bytes of {key}").into_bytes(),
            video: false,
            taken,
            trashed: false,
            favorite: false,
            archived: false,
            place: None,
            no_hash: false,
        }
    }

    pub fn video(key: &str, name: &str, taken: i64) -> Media {
        Media {
            video: true,
            ..Media::photo(key, name, taken)
        }
    }

    pub fn dedup_key(&self) -> String {
        key_of_sha1(&sha1(&self.bytes))
    }

    fn encode(&self, w: &mut Writer) {
        w.string(1, &self.key);
        w.message(2, |meta| {
            meta.string(4, &self.name)
                .varint(7, self.taken as u64)
                .varint(8, 7_200_000)
                .varint(9, (self.taken + 60_000) as u64)
                .varint(10, self.bytes.len() as u64);
            if self.trashed {
                meta.message(16, |t| {
                    t.varint(3, (self.taken + 120_000) as u64);
                });
            }
            if !self.no_hash {
                meta.message(21, |d| {
                    d.string(1, &self.dedup_key());
                });
            }
            if self.archived {
                meta.message(29, |a| {
                    a.varint(1, 1);
                });
            }
            if self.favorite {
                meta.message(31, |f| {
                    f.varint(1, 1);
                });
            }
            meta.message(35, |q| {
                q.varint(3, 2);
            });
        });
        let url = format!("https://lh3.googleusercontent.com/dl/{}", self.key);
        w.message(5, |media| {
            if self.video {
                media.varint(1, 2).message(3, |v| {
                    v.message(2, |u| {
                        u.string(1, &url);
                    })
                    .message(4, |s| {
                        s.varint(1, 4_000).varint(4, 1920).varint(5, 1080);
                    });
                });
            } else {
                media.varint(1, 1).message(2, |p| {
                    p.message(1, |f| {
                        f.string(1, &url).message(9, |px| {
                            px.varint(1, 4000).varint(2, 3000);
                        });
                    });
                });
            }
        });
        if let Some(place) = &self.place {
            w.message(17, |loc| {
                loc.message(5, |p| {
                    p.message(2, |n| {
                        n.string(1, place);
                    });
                });
            });
        }
    }
}

#[derive(Debug, Clone)]
enum Change {
    Upsert(String),
    Remove(String),
}

#[derive(Default)]
pub struct State {
    library: Vec<Media>,
    /// Every change since the server started; a sync token is a length of this.
    changes: Vec<Change>,
    pub page_size: usize,
    /// The access token the calls must carry is `token-<serial>`.
    serial: u32,
    pub signed_out: bool,
    /// `METHOD path`, in order.
    pub requests: Vec<String>,
    /// Item links that serve other bytes than the listed ones.
    pub corrupt: HashSet<String>,
    /// Item links that answer 500.
    pub broken: HashSet<String>,
    /// An item link that does not answer until [`Fake::release`].
    pub stall: Option<String>,
    stalled: bool,
    released: bool,
    /// Listing calls from this one on (counted from 1) answer 500; 0 is never.
    pub fail_listing_from: usize,
    listing_calls: usize,
    uploads: Vec<(String, Vec<u8>)>,
    pub reject_uploads: bool,
    pub trash_calls: Vec<Vec<String>>,
}

impl State {
    fn media(&self, key: &str) -> Option<&Media> {
        self.library.iter().find(|m| m.key == key)
    }

    pub fn put(&mut self, media: Media) {
        self.changes.push(Change::Upsert(media.key.clone()));
        match self.library.iter_mut().find(|m| m.key == media.key) {
            Some(slot) => *slot = media,
            None => self.library.push(media),
        }
    }

    pub fn edit(&mut self, key: &str, change: impl FnOnce(&mut Media)) {
        let mut media = self.media(key).expect("a media item of that key").clone();
        change(&mut media);
        self.put(media);
    }

    /// Gone for good.
    pub fn remove(&mut self, key: &str) {
        self.library.retain(|m| m.key != key);
        self.changes.push(Change::Remove(key.into()));
    }

    /// Gone without a trace: no change is recorded, as when a sync token is
    /// too old to cover it.
    pub fn vanish(&mut self, key: &str) {
        self.library.retain(|m| m.key != key);
    }

    /// The access token ends early: the next call with it is answered 401.
    pub fn expire_token(&mut self) {
        self.serial += 1;
    }

    pub fn count(&self, request: &str) -> usize {
        self.requests.iter().filter(|r| r.starts_with(request)).count()
    }

    fn page(&self, resume: Option<&str>, sync: Option<&str>) -> Result<Vec<u8>, u16> {
        let now = self.changes.len();
        let size = self.page_size.max(1);
        // (the entries to choose from, the offset, the prefix of the next resume token, the sync token to send)
        let (entries, offset, prefix, sync_out): (Vec<Change>, usize, String, Option<String>) = match (resume, sync) {
            // The first listing: everything, and the token of this moment.
            (None, Some("")) => {
                let all = self.library.iter().map(|m| Change::Upsert(m.key.clone())).collect();
                (all, 0, format!("init:{now}:"), Some(format!("sync:{now}")))
            }
            (Some(resume), None) => {
                let rest = resume.strip_prefix("init:").ok_or(400u16)?;
                let (at, offset) = rest.split_once(':').ok_or(400u16)?;
                let all = self.library.iter().map(|m| Change::Upsert(m.key.clone())).collect();
                (all, offset.parse().map_err(|_| 400u16)?, format!("init:{at}:"), None)
            }
            (None, Some(sync)) => {
                let since: usize = sync.strip_prefix("sync:").and_then(|n| n.parse().ok()).ok_or(400u16)?;
                let changed = self.changes.get(since..).ok_or(400u16)?.to_vec();
                (changed, 0, format!("delta:{since}:{now}:"), Some(format!("sync:{now}")))
            }
            (Some(resume), Some(sync)) => {
                let rest = resume.strip_prefix("delta:").ok_or(400u16)?;
                let parts: Vec<&str> = rest.split(':').collect();
                let [since, until, offset] = parts.as_slice() else {
                    return Err(400);
                };
                if sync != format!("sync:{since}") {
                    return Err(400);
                }
                let (since, until): (usize, usize) =
                    (since.parse().map_err(|_| 400u16)?, until.parse().map_err(|_| 400u16)?);
                let changed = self.changes.get(since..until).ok_or(400u16)?.to_vec();
                (
                    changed,
                    offset.parse().map_err(|_| 400u16)?,
                    format!("delta:{since}:{until}:"),
                    None,
                )
            }
            (None, None) => return Err(400),
        };
        let end = (offset + size).min(entries.len());
        let mut root = Writer::default();
        if end < entries.len() {
            root.string(1, &format!("{prefix}{end}"));
        }
        for change in entries.get(offset..end).unwrap_or_default() {
            match change {
                Change::Upsert(key) => {
                    // Changed and then removed: only the removal is left to tell.
                    if let Some(media) = self.media(key) {
                        root.message(2, |entry| media.encode(entry));
                    }
                }
                Change::Remove(key) => {
                    root.message(9, |removal| {
                        removal.message(1, |what| {
                            what.varint(1, 1).message(2, |k| {
                                k.string(1, key);
                            });
                        });
                    });
                }
            }
        }
        if let Some(token) = sync_out {
            root.string(6, &token);
        }
        root.varint(7, 1);
        let mut top = Writer::default();
        top.bytes(1, &root.finish());
        Ok(top.finish())
    }
}

pub struct Fake {
    pub url: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("a header")
}

fn request_header(request: &Request, name: &str) -> Option<String> {
    request
        .headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str().to_string())
}

fn status(code: u16) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_data(Vec::new()).with_status_code(code)
}

fn bytes(body: Vec<u8>) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_data(body)
}

impl Fake {
    pub fn start(library: Vec<Media>) -> Fake {
        let server = Server::http("127.0.0.1:0").expect("a port");
        let url = format!("http://{}", server.server_addr().to_ip().expect("an address"));
        let state = Arc::new(Mutex::new(State {
            library,
            page_size: 100,
            ..State::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (state, stop) = (state.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    if let Ok(Some(request)) = server.recv_timeout(Duration::from_millis(20)) {
                        handle(&state, &stop, request);
                    }
                }
            })
        };
        Fake {
            url,
            state,
            stop,
            thread: Some(thread),
        }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// Waits until the stalled item link has been asked for.
    pub fn wait_for_stall(&self) {
        for _ in 0..1500 {
            if self.state().stalled {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the stalled link was never asked for");
    }

    /// Lets the stalled link answer, and stalls no more.
    pub fn release(&self) {
        let mut state = self.state();
        state.stall = None;
        state.released = true;
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn handle(state: &Mutex<State>, stop: &AtomicBool, mut request: Request) {
    let mut body = Vec::new();
    let _ = request.as_reader().read_to_end(&mut body);
    let method = request.method().clone();
    let url = request.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let mut s = state.lock().unwrap();
    s.requests.push(format!("{method} {path}"));

    if path == "/auth" {
        let response = if s.signed_out {
            bytes(b"Error=BadAuthentication\n".to_vec()).with_status_code(403)
        } else {
            let expiry = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs())
                + 3600;
            bytes(format!("Auth=token-{}\nExpiry={expiry}\n", s.serial).into_bytes())
        };
        let _ = request.respond(response);
        return;
    }
    if request_header(&request, "Authorization") != Some(format!("Bearer token-{}", s.serial)) {
        let _ = request.respond(status(401));
        return;
    }

    let response = match (&method, path) {
        (Method::Post, LISTING) => {
            s.listing_calls += 1;
            if s.fail_listing_from != 0 && s.listing_calls >= s.fail_listing_from {
                status(500)
            } else {
                let tokens = Message::parse(&body)
                    .ok()
                    .and_then(|top| top.message(1))
                    .map(|inner| (inner.string(4), inner.string(6)));
                match tokens {
                    Some((resume, sync)) => match s.page(resume.as_deref(), sync.as_deref()) {
                        Ok(page) => bytes(page),
                        Err(code) => status(code),
                    },
                    None => status(400),
                }
            }
        }
        (Method::Get, link) if link.starts_with("/dl/") => {
            let link = &link["/dl/".len()..];
            let (key, suffix) = link.split_once('=').unwrap_or((link, ""));
            let key = key.to_string();
            if s.stall.as_deref() == Some(&key) {
                s.stalled = true;
                drop(s);
                while !stop.load(Ordering::Relaxed) && !state.lock().unwrap().released {
                    std::thread::sleep(Duration::from_millis(10));
                }
                s = state.lock().unwrap();
            }
            match s.media(&key) {
                _ if s.broken.contains(&key) => status(500),
                None => status(404),
                Some(media) if s.corrupt.contains(&key) => {
                    // The right length, the wrong bytes.
                    bytes(media.bytes.iter().map(|b| b ^ 0xff).collect())
                }
                // `=d` on a video is a poster, not the video.
                Some(media) => match (suffix, media.video) {
                    ("d", false) | ("dv", true) => bytes(media.bytes.clone()),
                    ("d", true) => bytes(b"a JPEG poster".to_vec()),
                    _ => status(400),
                },
            }
        }
        (Method::Post, FIND_BY_HASH) => {
            let hash = Message::parse(&body)
                .ok()
                .and_then(|m| m.at(&[1, 1]))
                .and_then(|m| m.bytes(1).map(<[u8]>::to_vec));
            let found = hash.and_then(|h| {
                s.library
                    .iter()
                    .find(|m| sha1(&m.bytes)[..] == h[..])
                    .map(|m| m.key.clone())
            });
            let mut w = Writer::default();
            w.message(1, |m| {
                if let Some(key) = &found {
                    m.message(2, |m| {
                        m.message(2, |m| {
                            m.string(1, key);
                        });
                    });
                }
            });
            bytes(w.finish())
        }
        (Method::Post, UPLOAD) => {
            let declared = request_header(&request, "X-Upload-Content-Length").is_some()
                && request_header(&request, "X-Goog-Hash").is_some_and(|h| h.starts_with("sha1="));
            if declared {
                let id = format!("upload-{}", s.uploads.len() + 1);
                s.uploads.push((id.clone(), Vec::new()));
                bytes(Vec::new()).with_header(header("X-GUploader-UploadID", &id))
            } else {
                status(400)
            }
        }
        (Method::Put, UPLOAD) => {
            let id = query.strip_prefix("upload_id=").unwrap_or_default().to_string();
            let length = request_header(&request, "Content-Length").and_then(|l| l.parse::<usize>().ok());
            match s.uploads.iter_mut().find(|(i, _)| *i == id) {
                Some(slot) if length == Some(body.len()) => {
                    slot.1 = body.clone();
                    let mut w = Writer::default();
                    w.string(1, &id).varint(2, body.len() as u64);
                    bytes(w.finish())
                }
                _ => status(400),
            }
        }
        (Method::Post, COMMIT_UPLOAD) => {
            let commit = Message::parse(&body).ok().and_then(|m| m.message(1));
            let parts = commit.and_then(|c| {
                Some((
                    c.message(1)?.string(1)?,
                    c.string(2)?,
                    c.bytes(3)?.to_vec(),
                    c.at(&[4])?.int(1)?,
                ))
            });
            let stored = parts.and_then(|(id, name, hash, modified)| {
                let (_, data) = s.uploads.iter().find(|(i, _)| *i == id)?;
                (sha1(data)[..] == hash[..]).then(|| (name, data.clone(), modified))
            });
            let mut w = Writer::default();
            match stored {
                Some((name, data, modified)) if !s.reject_uploads => {
                    let key = format!("uploaded-{}", s.library.len() + 1);
                    let mut media = Media::photo(&key, &name, modified * 1000);
                    media.bytes = data;
                    s.put(media);
                    w.message(1, |m| {
                        m.message(3, |m| {
                            m.string(1, &key);
                        });
                    });
                }
                _ => {
                    w.message(1, |_| {});
                }
            }
            bytes(w.finish())
        }
        (Method::Post, MOVE_TO_TRASH) => match Message::parse(&body) {
            // Only "to the trash": anything else would be deletion for good.
            Ok(m) if m.int(2) == Some(1) && m.int(4) == Some(1) => {
                let keys: Vec<String> = m
                    .all(3)
                    .filter_map(|v| match v {
                        google_photos::proto::Value::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
                        _ => None,
                    })
                    .collect();
                let hit: Vec<String> = s
                    .library
                    .iter()
                    .filter(|m| keys.contains(&m.dedup_key()))
                    .map(|m| m.key.clone())
                    .collect();
                for key in hit {
                    s.edit(&key, |m| m.trashed = true);
                }
                s.trash_calls.push(keys);
                bytes(Vec::new())
            }
            _ => status(400),
        },
        _ => status(404),
    };
    drop(s);
    let _ = request.respond(response);
}
