//! One answer of the library listing, read into items.
//!
//! The listing is the phone app's sync: a schemaless protobuf whose field
//! numbers were worked out by the gpmc project (its `db_update_parser.py`),
//! which this follows. A field that is absent or of another shape reads as
//! absent; only an item without its key is dropped.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::proto::{Malformed, Message};

pub const PHOTO: i64 = 1;
pub const VIDEO: i64 = 2;

/// A photo or video as Google lists it. Times are Unix milliseconds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Item {
    /// Google's key for the item: the id every command takes.
    pub media_key: String,
    pub file_name: String,
    /// The URL-safe base64 SHA-1 of the original file; the media key when
    /// the listing carried no hash.
    pub dedup_key: String,
    /// [`PHOTO`] or [`VIDEO`].
    pub kind: i64,
    pub size: i64,
    /// When it was taken, in UTC.
    pub taken: i64,
    /// The camera's offset from UTC when it was taken.
    pub tz_offset: Option<i64>,
    /// When Google received it.
    pub uploaded: i64,
    /// When it was moved to the trash; 0 when it is not there.
    pub trashed: i64,
    pub archived: bool,
    pub favorite: bool,
    pub locked: bool,
    /// Stored as uploaded, not recompressed ("storage saver").
    pub original_quality: bool,
    /// gpmc's `is_canonical`: kept as listed, its meaning unverified.
    pub canonical: bool,
    /// `self`, `partner` or `shared`.
    pub origin: String,
    pub content_version: i64,
    pub width: Option<i64>,
    pub height: Option<i64>,
    /// A video's (or a motion photo's) length in milliseconds.
    pub duration: Option<i64>,
    /// Where the bytes are served: `=d` after it is the original photo,
    /// `=dv` the original video.
    pub remote_url: String,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub place: Option<String>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub aperture: Option<f64>,
    pub shutter_speed: Option<f64>,
    pub iso: Option<i64>,
    pub focal_length: Option<f64>,
    pub edited: bool,
    /// A photo with a short video inside the same file.
    pub motion_photo: bool,
}

impl Item {
    /// The SHA-1 of the original file, when the dedup key is one.
    pub fn sha1(&self) -> Option<[u8; 20]> {
        sha1_of_key(&self.dedup_key)
    }
}

/// The 20 bytes a dedup key encodes; `None` for a key that is no SHA-1.
pub fn sha1_of_key(key: &str) -> Option<[u8; 20]> {
    URL_SAFE_NO_PAD.decode(key).ok()?.try_into().ok()
}

/// The dedup key of a SHA-1.
pub fn key_of_sha1(sha1: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(sha1)
}

/// One answer: a page of items and removals, and the tokens to go on with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Page {
    /// Asks for what changed after this answer; empty when Google sent none.
    pub sync_token: String,
    /// Asks for the next page of this listing; empty on the last one.
    pub resume_token: String,
    pub items: Vec<Item>,
    /// Media keys of items that are gone for good.
    pub removed: Vec<String>,
    /// Google says more changes are waiting behind the new sync token.
    pub more: bool,
    /// Entries that could not be read as an item.
    pub skipped: usize,
}

/// A coordinate sent as degrees times ten million in a signed 32-bit number.
fn degrees(m: &Message, number: u32) -> Option<f64> {
    m.int(number).map(|n| f64::from(n as i32) / 1e7)
}

/// A number sent as the bits of a 32-bit float.
fn float_bits(m: &Message, number: u32) -> Option<f64> {
    m.int(number).map(|n| f64::from(f32::from_bits(n as u32)))
}

fn nested_int(m: &Message, path: &[u32], number: u32) -> Option<i64> {
    m.at(path)?.int(number)
}

fn item(entry: &Message) -> Option<Item> {
    let media_key = entry.string(1).filter(|k| !k.is_empty())?;
    let meta = entry.message(2).unwrap_or_default();
    let media = entry.message(5).unwrap_or_default();
    let location = entry.message(17).unwrap_or_default();

    let dedup_key = meta
        .message(21)
        .and_then(|m| m.string(1))
        .filter(|k| !k.is_empty())
        .or_else(|| meta.at(&[13]).and_then(|m| m.bytes(1)).map(key_of_sha1))
        .unwrap_or_else(|| media_key.clone());

    let mut item = Item {
        file_name: meta
            .string(4)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("{media_key}.bin")),
        dedup_key,
        kind: media.int(1).unwrap_or(0),
        size: meta.int(10).unwrap_or(0),
        taken: meta.int(7).unwrap_or(0),
        tz_offset: meta.int(8),
        uploaded: meta.int(9).unwrap_or(0),
        trashed: nested_int(&meta, &[16], 3).unwrap_or(0),
        archived: nested_int(&meta, &[29], 1) == Some(1),
        favorite: nested_int(&meta, &[31], 1) == Some(1),
        locked: nested_int(&meta, &[39], 1) == Some(1),
        original_quality: nested_int(&meta, &[35], 3) == Some(2),
        // gpmc's reading of property 27. Most items of a real library carry
        // it, so what it means is not known; nothing here acts on it.
        canonical: !meta.messages(5).iter().any(|p| p.int(1) == Some(27)),
        origin: match nested_int(&meta, &[30], 1) {
            Some(3) => "partner",
            Some(4) => "shared",
            _ => "self",
        }
        .to_string(),
        content_version: meta.int(26).unwrap_or(0),
        latitude: location.message(1).and_then(|m| degrees(&m, 1)),
        longitude: location.message(1).and_then(|m| degrees(&m, 2)),
        place: location.at(&[5, 2]).and_then(|m| m.string(1)).filter(|p| !p.is_empty()),
        media_key,
        ..Item::default()
    };

    if let Some(photo) = media.message(2) {
        item.edited = photo.has(4);
        let file = photo.message(1).unwrap_or_default();
        item.remote_url = file.string(1).unwrap_or_default();
        if let Some(pixels) = file.message(9) {
            item.width = pixels.int(1);
            item.height = pixels.int(2);
            if let Some(camera) = pixels.message(5) {
                item.make = camera.string(1);
                item.model = camera.string(2);
                item.aperture = float_bits(&camera, 4);
                item.shutter_speed = float_bits(&camera, 5);
                item.iso = camera.int(6);
                item.focal_length = float_bits(&camera, 7);
            }
        }
    }
    if let Some(video) = media.message(3) {
        if let Some(url) = video.message(2).and_then(|m| m.string(1)).filter(|u| !u.is_empty()) {
            item.remote_url = url;
        }
        if let Some(stream) = video.message(4) {
            item.duration = stream.int(1);
            item.width = stream.int(4);
            item.height = stream.int(5);
        }
    }
    if let Some(motion) = media.at(&[5, 2, 4]) {
        item.motion_photo = true;
        item.duration = motion.int(1);
    }
    Some(item)
}

/// The media key of a removal; other kinds of removal (albums, shared
/// collections) are not items.
fn removal(entry: &Message) -> Option<String> {
    let what = entry.message(1)?;
    (what.int(1) == Some(1))
        .then(|| what.message(2)?.string(1))
        .flatten()
        .filter(|k| !k.is_empty())
}

/// Reads one answer of the listing.
pub fn parse_page(body: &[u8]) -> Result<Page, Malformed> {
    let top = Message::parse(body)?;
    let Some(root) = top.message(1) else {
        return Ok(Page::default());
    };
    let entries = root.messages(2);
    let items: Vec<Item> = entries.iter().filter_map(item).collect();
    Ok(Page {
        resume_token: root.string(1).unwrap_or_default(),
        sync_token: root.string(6).unwrap_or_default(),
        skipped: entries.len() - items.len(),
        items,
        removed: root.messages(9).iter().filter_map(removal).collect(),
        more: root.int(7) == Some(2),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Writer;

    /// A made-up answer written once by the encoder gpmc uses
    /// (blackboxprotobuf), so this reader is not only checked against this
    /// crate's own writer.
    const SYNTHETIC: &[u8] = include_bytes!("../tests/fixtures/library_page.bin");

    #[test]
    fn an_answer_from_another_encoder_reads_into_items() {
        let page = parse_page(SYNTHETIC).unwrap();
        assert_eq!(page.resume_token, "resume-2");
        assert_eq!(page.sync_token, "sync-1");
        assert!(page.more);
        assert_eq!(page.skipped, 1, "the entry without a media key");
        assert_eq!(page.removed, ["gone-key"], "an album's removal is not an item's");
        assert_eq!(page.items.len(), 3);

        let photo = &page.items[0];
        let sha1: Vec<u8> = (0..20).collect();
        assert_eq!(
            photo,
            &Item {
                media_key: "photo-key".into(),
                file_name: "IMG_0001.HEIC".into(),
                dedup_key: key_of_sha1(&sha1),
                kind: PHOTO,
                size: 2_345_678,
                taken: 1_700_000_000_123,
                tz_offset: Some(-18_000_000),
                uploaded: 1_700_000_100_000,
                trashed: 0,
                archived: false,
                favorite: true,
                locked: false,
                original_quality: true,
                canonical: true,
                origin: "self".into(),
                content_version: 3,
                width: Some(4032),
                height: Some(3024),
                duration: None,
                remote_url: "https://lh3.googleusercontent.com/made-up/photo".into(),
                latitude: Some(60.1699),
                longitude: Some(-24.9384),
                place: Some("Somewhere".into()),
                make: Some("Maker".into()),
                model: Some("Model 1".into()),
                aperture: Some(1.5),
                shutter_speed: Some(0.25),
                iso: Some(100),
                focal_length: Some(4.25),
                edited: true,
                motion_photo: false,
            }
        );
        assert_eq!(photo.sha1().unwrap().to_vec(), sha1);

        let video = &page.items[1];
        assert_eq!(video.kind, VIDEO);
        assert_eq!(video.remote_url, "https://lh3.googleusercontent.com/made-up/video");
        assert_eq!(
            (video.duration, video.width, video.height),
            (Some(12_500), Some(1920), Some(1080))
        );
        assert_eq!(video.trashed, 1_700_000_200_000);
        assert!(video.archived && !video.favorite && !video.original_quality && !video.canonical);
        assert_eq!(video.origin, "partner");
        assert_eq!(video.tz_offset, Some(7_200_000));
        assert_eq!((video.latitude, video.place.as_deref()), (None, None));

        // No hash anywhere: the media key stands in, and is no SHA-1.
        let bare = &page.items[2];
        assert_eq!(bare.file_name, "bare-key.bin");
        assert_eq!(bare.dedup_key, "bare-key");
        assert_eq!(bare.sha1(), None);
        assert_eq!(bare.remote_url, "");
    }

    #[test]
    fn the_hash_field_stands_in_for_a_missing_dedup_key() {
        let sha1 = [7u8; 20];
        let mut w = Writer::default();
        w.message(1, |root| {
            root.message(2, |entry| {
                entry.string(1, "k").message(2, |meta| {
                    meta.message(13, |hash| {
                        hash.bytes(1, &sha1);
                    });
                });
            });
        });
        let page = parse_page(&w.finish()).unwrap();
        assert_eq!(page.items[0].dedup_key, key_of_sha1(&sha1));
        assert_eq!(page.items[0].sha1(), Some(sha1));
        assert!(!page.more);
        assert_eq!((page.sync_token.as_str(), page.resume_token.as_str()), ("", ""));
    }

    #[test]
    fn an_answer_with_nothing_in_it_is_an_empty_page() {
        assert_eq!(parse_page(&[]).unwrap(), Page::default());
        assert!(parse_page(&[0x0a, 0x05, 1]).is_err());
    }

    #[test]
    fn dedup_keys_are_unpadded_url_safe_base64_of_a_sha1() {
        // SHA-1 of the empty file.
        let sha1 = [
            0xda, 0x39, 0xa3, 0xee, 0x5e, 0x6b, 0x4b, 0x0d, 0x32, 0x55, 0xbf, 0xef, 0x95, 0x60, 0x18, 0x90, 0xaf, 0xd8,
            0x07, 0x09,
        ];
        assert_eq!(key_of_sha1(&sha1), "2jmj7l5rSw0yVb_vlWAYkK_YBwk");
        assert_eq!(sha1_of_key("2jmj7l5rSw0yVb_vlWAYkK_YBwk"), Some(sha1));
        for not_a_sha1 in [
            "",
            "AF1QipMadeUpMediaKey",
            "2jmj7l5rSw0yVb_vlWAYkK_YBw",
            "2jmj7l5rSw0yVb/vlWAYkK+YBwk",
        ] {
            assert_eq!(sha1_of_key(not_a_sha1), None, "{not_a_sha1}");
        }
    }
}
