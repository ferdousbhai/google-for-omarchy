//! The two calls that change the library: upload a file, and move items to
//! the trash. Nothing here deletes for good, and nothing else in the crate
//! writes to Google.
//!
//! Both follow gpmc (`get_upload_token`, `find_remote_media_by_hash`,
//! `upload_file`, `commit_upload`, `move_remote_media_to_trash`), and their
//! request bodies are held to gpmc's bytes by the tests. They have only ever
//! been run against the test server, never against Google.

use std::io::Read;
use std::path::Path;
use std::time::UNIX_EPOCH;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use google_session::Error as SessionError;
use sha1::{Digest, Sha1};

use crate::api::{ANDROID_API, Api, Body, CLIENT_VERSION, read_answer};
use crate::proto::{Message, Writer};
use crate::{Error, Result};

const APP_CALLS: &str = "/6439526531001121323";
const FIND_BY_HASH: &str = "5084965799730810217";
const COMMIT_UPLOAD: &str = "16538846908252377752";
const MOVE_TO_TRASH: &str = "17490284929287180316";
const UPLOAD_PATH: &str = "/data/upload/uploadmedia/interactive";

const MAKE: &str = "Google";
/// The phone the upload is said to come from. Google stores a Pixel 8's
/// uploads against the account's storage like anyone's; gpmc's default, the
/// first Pixel XL, has them stored without counting, which this does not
/// claim.
const MODEL: &str = "Pixel 8";
/// Store the file as it is, not recompressed.
const ORIGINAL_QUALITY: u64 = 3;
/// The trash call takes this many items at most at a time (gpmc's batch).
const TRASH_BATCH: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uploaded {
    pub media_key: String,
    /// Google already had these bytes: nothing was sent.
    pub duplicate: bool,
}

fn bad(what: &str) -> Error {
    Error::Session(SessionError::BadResponse(what.to_string()))
}

pub fn upload_token_body(size: u64) -> Vec<u8> {
    let mut w = Writer::default();
    w.varint(1, 2).varint(2, 2).varint(3, 1).varint(4, 3).varint(7, size);
    w.finish()
}

pub fn find_by_hash_body(sha1: &[u8; 20]) -> Vec<u8> {
    let mut w = Writer::default();
    w.message(1, |m| {
        m.message(1, |h| {
            h.bytes(1, sha1);
        })
        .message(2, |_| {});
    });
    w.finish()
}

/// `upload_answer` is what the upload call returned, passed on as it came.
pub fn commit_body(upload_answer: &[u8], file_name: &str, sha1: &[u8; 20], modified: u64, model: &str) -> Vec<u8> {
    let mut w = Writer::default();
    w.message(1, |m| {
        m.bytes(1, upload_answer)
            .string(2, file_name)
            .bytes(3, sha1)
            .message(4, |t| {
                t.varint(1, modified).varint(2, 46_000_000);
            })
            .varint(7, ORIGINAL_QUALITY)
            .varint(10, 1);
    })
    .message(2, |device| {
        device.string(3, model).string(4, MAKE).varint(5, ANDROID_API);
    })
    .bytes(3, &[1, 3]);
    w.finish()
}

/// Field 2 and 4 set to 1 are "to the trash"; gpmc's permanent deletion is
/// the same call with 2 there, which this never sends.
pub fn trash_body(dedup_keys: &[&str]) -> Vec<u8> {
    let mut w = Writer::default();
    w.varint(2, 1);
    for key in dedup_keys {
        w.string(3, key);
    }
    w.varint(4, 1)
        .message(8, |m| {
            m.message(4, |m| {
                m.message(2, |_| {})
                    .message(3, |m| {
                        m.message(1, |_| {});
                    })
                    .message(4, |_| {})
                    .message(5, |m| {
                        m.message(1, |_| {});
                    });
            });
        })
        .message(9, |m| {
            m.varint(1, 5).message(2, |m| {
                m.varint(1, CLIENT_VERSION).string(2, &ANDROID_API.to_string());
            });
        });
    w.finish()
}

fn file_sha1(path: &Path) -> Result<[u8; 20]> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha1::new();
    let mut block = vec![0u8; 1 << 16];
    loop {
        match file.read(&mut block) {
            Ok(0) => return Ok(hasher.finalize().into()),
            Ok(n) => hasher.update(&block[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// The media key Google has for a file with this SHA-1, if it has one.
fn find_by_hash(api: &Api, sha1: &[u8; 20]) -> Result<Option<String>> {
    let url = format!("{}{APP_CALLS}/{FIND_BY_HASH}", api.api_url());
    let answer = api.call(&url, &find_by_hash_body(sha1), false)?;
    let message = Message::parse(&answer).map_err(|_| bad("the answer to the duplicate check does not read"))?;
    Ok(message
        .at(&[1, 2, 2])
        .and_then(|m| m.string(1))
        .filter(|k| !k.is_empty()))
}

/// Uploads one file at original quality, unless Google already has the same
/// bytes, and returns its media key.
pub fn upload(api: &Api, path: &Path) -> Result<Uploaded> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(Error::Other(format!("{} is not a file", path.display())));
    }
    if meta.len() == 0 {
        return Err(Error::Other(format!("{} is empty", path.display())));
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| Error::Other(format!("{} has no file name", path.display())))?;
    let sha1 = file_sha1(path)?;
    if let Some(media_key) = find_by_hash(api, &sha1)? {
        return Ok(Uploaded {
            media_key,
            duplicate: true,
        });
    }

    let endpoint = format!("{}{UPLOAD_PATH}", api.upload_url());
    let size = meta.len();
    let hash = format!("sha1={}", STANDARD.encode(sha1));
    let begun = api.send(
        |agent| {
            agent
                .post(&endpoint)
                .set("Content-Type", "application/x-protobuf")
                .set("X-Goog-Hash", &hash)
                .set("X-Upload-Content-Length", &size.to_string())
        },
        Body::Bytes(&upload_token_body(size)),
    )?;
    let upload_id = begun
        .header("X-GUploader-UploadID")
        .filter(|id| !id.is_empty())
        .ok_or_else(|| bad("Google gave no upload id"))?
        .to_string();

    let sent = api.send(
        |agent| agent.put(&endpoint).query("upload_id", &upload_id),
        Body::File(path),
    )?;
    let upload_answer = read_answer(sent)?;
    if Message::parse(&upload_answer).is_err() || upload_answer.is_empty() {
        return Err(bad("the answer to the upload does not read"));
    }

    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let url = format!("{}{APP_CALLS}/{COMMIT_UPLOAD}", api.api_url());
    let answer = api.call(
        &url,
        &commit_body(&upload_answer, &file_name, &sha1, modified, MODEL),
        true,
    )?;
    let media_key = Message::parse(&answer)
        .ok()
        .and_then(|m| m.at(&[1, 3]))
        .and_then(|m| m.string(1))
        .filter(|k| !k.is_empty())
        .ok_or_else(|| Error::Other(format!("Google did not accept {file_name}")))?;
    Ok(Uploaded {
        media_key,
        duplicate: false,
    })
}

/// Moves the items with these dedup keys to Google's trash.
pub fn trash(api: &Api, dedup_keys: &[&str]) -> Result<()> {
    let url = format!("{}{APP_CALLS}/{MOVE_TO_TRASH}", api.api_url());
    for batch in dedup_keys.chunks(TRASH_BATCH) {
        api.call(&url, &trash_body(batch), false)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What gpmc 0.9.0's `encode_message` produced for the same values,
    /// captured offline.
    const UPLOAD_TOKEN: &[u8] = include_bytes!("../tests/fixtures/gpmc/upload_token.bin");
    const FIND_HASH: &[u8] = include_bytes!("../tests/fixtures/gpmc/find_hash.bin");
    const COMMIT: &[u8] = include_bytes!("../tests/fixtures/gpmc/commit.bin");
    const TRASH_ONE: &[u8] = include_bytes!("../tests/fixtures/gpmc/trash_one.bin");
    const TRASH_TWO: &[u8] = include_bytes!("../tests/fixtures/gpmc/trash_two.bin");

    fn sha1() -> [u8; 20] {
        std::array::from_fn(|i| i as u8)
    }

    #[test]
    fn request_bodies_are_gpmcs_byte_for_byte() {
        assert_eq!(upload_token_body(123_456_789), UPLOAD_TOKEN);
        assert_eq!(find_by_hash_body(&sha1()), FIND_HASH);
        assert_eq!(trash_body(&["dedup-key-one"]), TRASH_ONE);
        assert_eq!(trash_body(&["dedup-key-one", "dedup-key-two"]), TRASH_TWO);
        // gpmc's default model, to compare; the upload answer is a made-up
        // message {1: 7, 2: bytes}.
        let mut answer = Writer::default();
        answer.varint(1, 7).bytes(2, b"\x01\x02\x03opaque");
        assert_eq!(
            commit_body(&answer.finish(), "made up.jpg", &sha1(), 1_700_000_000, "Pixel XL"),
            COMMIT
        );
    }

    #[test]
    fn the_trash_call_never_asks_for_permanent_deletion() {
        let body = trash_body(&["k"]);
        let m = Message::parse(&body).unwrap();
        assert_eq!((m.int(2), m.int(4)), (Some(1), Some(1)));
    }
}
