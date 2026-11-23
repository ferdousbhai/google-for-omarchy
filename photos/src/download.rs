//! Originals, saved among the owner's own files.
//!
//! An original goes to `<library>/<YYYY>/<MM>/<file name>`, the year and
//! month being those of the time it was taken, in UTC. That is where iCloud
//! Photos puts its downloads and how it names them (`photos/src/thumbs.rs`
//! there), because the two share the Pictures folder: a name that is taken
//! becomes `IMG_0001 (2).HEIC`, and nothing that is already there is ever
//! replaced.
//!
//! Before downloading, the folder is searched for the file. iCloud Photos
//! takes a file with the item's name and exact size for its own; Google also
//! lists the SHA-1 of every original, so here such a file is hashed and is
//! the item's only if the hash agrees. Then the same photo downloaded by
//! iCloud Photos is found instead of fetched again, and a different photo
//! that happens to share name and size is left alone. A file of the right
//! size under any other name in that folder is hashed too. For an item
//! Google lists without a hash, name and size decide, as in iCloud Photos.
//!
//! A download is written to a hidden temporary file in the destination
//! folder, checked against the listed size and SHA-1, and only then moved to
//! its name with a rename that fails rather than replace.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha1::{Digest, Sha1};

use crate::catalog::{Catalog, Row};
use crate::library::{Item, VIDEO, key_of_sha1};
use crate::{Error, Result};

const TEMP_PREFIX: &str = ".google-photos-";
const TEMP_SUFFIX: &str = ".part";
/// A temporary file nothing wrote to for this long was left by a download
/// that was killed.
const STALE_TEMPORARY: Duration = Duration::from_secs(24 * 60 * 60);

/// The longest file name Linux takes, in bytes.
const NAME_MAX: usize = 255;
/// Room a saved name keeps for " (9999)".
const NAME_ROOM: usize = " (9999)".len() + 8;
/// A longer "extension" is part of the stem.
const EXT_MAX: usize = 16;

/// Where an item's original is, and whether this call fetched it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub path: PathBuf,
    /// False when the file was already in the folder.
    pub downloaded: bool,
}

fn split_name(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// Google's file name made safe to save: no `/`, no control characters or
/// invisible direction marks (which can make "gpj.exe" show as "exe.jpg"),
/// and short enough to number.
pub fn safe_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c == '/' || c == '\0' { '_' } else { c })
        .filter(|&c| {
            !c.is_control() && !matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    let s = match cleaned.trim() {
        "" | "." | ".." => return "photo".into(),
        s => s,
    };
    let (stem, ext) = match split_name(s) {
        (stem, ext) if ext.len() <= EXT_MAX => (stem, ext),
        _ => (s, ""),
    };
    let mut end = stem.len().min(NAME_MAX - NAME_ROOM - ext.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ext}", &stem[..end])
}

/// `<library>/<YYYY>/<MM>` of the time the item was taken, in UTC; of the
/// time Google received it when it lists no time taken.
pub fn month_dir(library: &Path, item: &Item) -> PathBuf {
    let ms = if item.taken > 0 { item.taken } else { item.uploaded };
    let (y, m, _) = icloud_session::time::civil_from_days(ms.div_euclid(86_400_000));
    library.join(format!("{y:04}")).join(format!("{m:02}"))
}

/// The `n`th name for the item in `dir`: its own name, then ` (2)`, ` (3)`…
/// before the extension.
pub fn numbered(dir: &Path, item: &Item, n: u32) -> PathBuf {
    let name = safe_filename(&item.file_name);
    let (stem, ext) = split_name(&name);
    if n == 1 {
        dir.join(format!("{stem}{ext}"))
    } else {
        dir.join(format!("{stem} ({n}){ext}"))
    }
}

fn file_sha1(path: &Path) -> io::Result<[u8; 20]> {
    let mut file = File::open(path)?;
    let mut hasher = Sha1::new();
    let mut block = vec![0u8; 1 << 16];
    loop {
        match file.read(&mut block) {
            Ok(0) => return Ok(hasher.finalize().into()),
            Ok(n) => hasher.update(&block[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// A plain file (not a link to one) of exactly the item's size.
fn of_size(path: &Path, item: &Item) -> bool {
    item.size > 0 && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == item.size as u64)
}

/// The item's original, if it is already in `dir`: see the module's notes.
pub fn find_existing(cat: &Catalog, dir: &Path, item: &Item) -> Result<Option<PathBuf>> {
    if item.size <= 0 {
        return Ok(None);
    }
    let sha1 = item.sha1();
    let mut seen = HashSet::new();
    // The names a download of this item can have, for as long as they are in use.
    for n in 1..10_000 {
        let path = numbered(dir, item, n);
        if std::fs::symlink_metadata(&path).is_err() {
            break;
        }
        if of_size(&path, item) {
            let ours = match sha1 {
                Some(sha1) => file_sha1(&path)? == sha1,
                None => !cat.path_taken(&path, &item.media_key)?,
            };
            if ours {
                return Ok(Some(path));
            }
        }
        seen.insert(path);
    }
    let Some(sha1) = sha1 else { return Ok(None) };
    // The same bytes under another name.
    let mut others: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(entries) => entries.flatten().map(|e| e.path()).collect(),
        Err(_) => return Ok(None),
    };
    others.sort();
    for path in others {
        let hidden = path.file_name().is_none_or(|n| n.to_string_lossy().starts_with('.'));
        if !hidden && !seen.contains(&path) && of_size(&path, item) && file_sha1(&path)? == sha1 {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// The first name for the item that nothing has: no file (not even a
/// dangling link), and no other item's recorded original.
pub fn free_name(cat: &Catalog, dir: &Path, item: &Item) -> Result<PathBuf> {
    for n in 1..10_000 {
        let path = numbered(dir, item, n);
        if std::fs::symlink_metadata(&path).is_err() && !cat.path_taken(&path, &item.media_key)? {
            return Ok(path);
        }
    }
    Err(Error::Other(format!("no free name for {}", item.file_name)))
}

/// Removes the temporary files that killed downloads left in `dir`: only
/// files with this tool's own temporary names, and only ones not written to
/// for a day, so never the file of a download that is running.
pub fn sweep_temporaries(dir: &Path, older_than: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let ours = name.starts_with(TEMP_PREFIX) && name.ends_with(TEMP_SUFFIX);
        let stale = entry
            .metadata()
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| m.modified().ok())
            .is_some_and(|at| at.elapsed().is_ok_and(|age| age >= older_than));
        if ours && stale && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Whether what arrived is the file Google lists: its size, and its SHA-1
/// when the dedup key is one.
fn verify(item: &Item, bytes: u64, sha1: &[u8; 20]) -> Result<()> {
    if item.size > 0 && bytes != item.size as u64 {
        return Err(Error::Checksum(format!(
            "the download of {} is {bytes} bytes, but Google lists {}",
            item.file_name, item.size
        )));
    }
    if let Some(listed) = item.sha1()
        && listed != *sha1
    {
        return Err(Error::Checksum(format!(
            "the download of {} does not match Google's checksum (SHA-1 {} instead of {})",
            item.file_name,
            key_of_sha1(sha1),
            item.dedup_key
        )));
    }
    Ok(())
}

/// The folder originals are saved under.
pub struct Library {
    root: PathBuf,
    swept: HashSet<PathBuf>,
}

impl Library {
    pub fn new(root: &Path) -> Library {
        Library {
            root: root.to_path_buf(),
            swept: HashSet::new(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The item's original in the folder: the file the catalog recorded, one
    /// found there ([`find_existing`]), or else one that `download` streams
    /// now. `download` is given the sink to write the bytes to and returns
    /// how many it wrote.
    pub fn fetch(
        &mut self,
        cat: &Catalog,
        row: &Row,
        download: impl FnOnce(&mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<u64>,
    ) -> Result<Fetched> {
        let item = &row.item;
        let found = |path: PathBuf| {
            Ok(Fetched {
                path,
                downloaded: false,
            })
        };
        if let Some(path) = row.existing().filter(|p| p.starts_with(&self.root)) {
            return found(path.clone());
        }
        let dir = month_dir(&self.root, item);
        if let Some(path) = find_existing(cat, &dir, item)? {
            cat.set_path(&item.media_key, Some(&path))?;
            return found(path);
        }

        std::fs::create_dir_all(&dir)?;
        if self.swept.insert(dir.clone()) {
            sweep_temporaries(&dir, STALE_TEMPORARY);
        }
        // Removed when dropped, unless it was moved to its name. Readable
        // like any saved file (the umask still applies), not private like a
        // temporary file usually is.
        let mut tmp = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .suffix(TEMP_SUFFIX)
            .permissions(std::fs::Permissions::from_mode(0o666))
            .tempfile_in(&dir)?;
        let mut hasher = Sha1::new();
        let bytes = download(&mut |block| {
            hasher.update(block);
            tmp.as_file_mut().write_all(block)
        })?;
        verify(item, bytes, &hasher.finalize().into())?;
        // An original is kept for good: on disk before it has its name.
        tmp.as_file().sync_all()?;

        for _ in 0..32 {
            let dest = free_name(cat, &dir, item)?;
            match tmp.persist_noclobber(&dest) {
                Ok(_) => {
                    cat.set_path(&item.media_key, Some(&dest))?;
                    return Ok(Fetched {
                        path: dest,
                        downloaded: true,
                    });
                }
                Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
                    // Something took the name meanwhile. If it is this same
                    // original (another run fetched it too), that file is it.
                    tmp = e.file;
                    if let Some(path) = find_existing(cat, &dir, item)? {
                        cat.set_path(&item.media_key, Some(&path))?;
                        return found(path);
                    }
                }
                Err(e) => return Err(e.error.into()),
            }
        }
        Err(Error::Other(format!("no free name for {}", item.file_name)))
    }
}

/// Is the item a video, whose original is behind another suffix of its link?
pub fn is_video(item: &Item) -> bool {
    item.kind == VIDEO
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{PHOTO, Page};

    fn sha1(bytes: &[u8]) -> [u8; 20] {
        Sha1::digest(bytes).into()
    }

    /// An item whose original is `bytes`, taken 2023-11-14 22:13:20 UTC.
    fn item(id: &str, name: &str, bytes: &[u8]) -> Item {
        Item {
            media_key: id.into(),
            file_name: name.into(),
            dedup_key: key_of_sha1(&sha1(bytes)),
            kind: PHOTO,
            size: bytes.len() as i64,
            taken: 1_700_000_000_000,
            origin: "self".into(),
            remote_url: "https://lh3.googleusercontent.com/x".into(),
            ..Item::default()
        }
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        library: Library,
        cat: Catalog,
    }

    impl Fixture {
        fn new() -> Fixture {
            let tmp = tempfile::tempdir().unwrap();
            Fixture {
                library: Library::new(&tmp.path().join("Pictures")),
                cat: Catalog::open_in_memory().unwrap(),
                _tmp: tmp,
            }
        }

        fn dir(&self) -> PathBuf {
            self.library.root().join("2023").join("11")
        }

        fn put(&self, name: &str, bytes: &[u8]) -> PathBuf {
            std::fs::create_dir_all(self.dir()).unwrap();
            let path = self.dir().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        }

        fn add(&self, item: &Item) -> Row {
            self.cat
                .apply(&Page {
                    items: vec![item.clone()],
                    ..Page::default()
                })
                .unwrap();
            self.cat.get(&item.media_key).unwrap().unwrap()
        }

        /// Fetches with a download that serves `served`, and says whether it was asked to.
        fn fetch(&mut self, item: &Item, served: &[u8]) -> (Result<Fetched>, bool) {
            let row = self.add(item);
            let mut asked = false;
            let result = self.library.fetch(&self.cat, &row, |sink| {
                asked = true;
                for block in served.chunks(3) {
                    sink(block)?;
                }
                Ok(served.len() as u64)
            });
            (result, asked)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.dir())
                .map(|d| {
                    d.flatten()
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            names.sort();
            names
        }

        fn recorded(&self, id: &str) -> Option<PathBuf> {
            self.cat.get(id).unwrap().unwrap().local_path
        }
    }

    #[test]
    fn an_original_goes_to_the_year_and_month_it_was_taken_in_utc() {
        let lib = Path::new("/p");
        let at = |taken, tz_offset, uploaded| {
            month_dir(
                lib,
                &Item {
                    taken,
                    tz_offset,
                    uploaded,
                    ..Item::default()
                },
            )
        };
        assert_eq!(at(1_700_000_000_000, None, 0), Path::new("/p/2023/11"));
        // 2024-01-01 00:30 UTC, taken at 19:30 on New Year's Eve five hours
        // west: the folder follows UTC, as iCloud Photos' does.
        assert_eq!(at(1_704_069_000_000, Some(-18_000_000), 0), Path::new("/p/2024/01"));
        // The last millisecond of a month, and the first of the next.
        assert_eq!(at(1_706_745_599_999, None, 0), Path::new("/p/2024/01"));
        assert_eq!(at(1_706_745_600_000, None, 0), Path::new("/p/2024/02"));
        // Before 1970.
        assert_eq!(at(-1, None, 1_700_000_000_000), Path::new("/p/2023/11"));
        // No time taken: when Google received it.
        assert_eq!(at(0, None, 1_600_000_000_000), Path::new("/p/2020/09"));
        assert_eq!(at(0, None, 0), Path::new("/p/1970/01"));
    }

    #[test]
    fn names_are_numbered_before_the_extension_as_icloud_photos_numbers_them() {
        let named = |name: &str, n| {
            let item = Item {
                file_name: name.into(),
                ..Item::default()
            };
            numbered(Path::new("/d"), &item, n)
        };
        assert_eq!(named("IMG_0001.HEIC", 1), Path::new("/d/IMG_0001.HEIC"));
        assert_eq!(named("IMG_0001.HEIC", 2), Path::new("/d/IMG_0001 (2).HEIC"));
        assert_eq!(named("IMG_0001.HEIC", 10), Path::new("/d/IMG_0001 (10).HEIC"));
        assert_eq!(named("archive.tar.gz", 2), Path::new("/d/archive.tar (2).gz"));
        assert_eq!(named("noext", 3), Path::new("/d/noext (3)"));
        assert_eq!(named(".hidden", 2), Path::new("/d/.hidden (2)"));
    }

    #[test]
    fn a_name_from_google_cannot_leave_the_folder_or_hide_its_extension() {
        assert_eq!(safe_filename("IMG 0001.jpg"), "IMG 0001.jpg");
        assert_eq!(safe_filename("../../etc/passwd"), ".._.._etc_passwd");
        assert_eq!(safe_filename("a/b.jpg"), "a_b.jpg");
        assert_eq!(safe_filename(".."), "photo");
        assert_eq!(safe_filename("  "), "photo");
        assert_eq!(safe_filename("evil\u{202E}gpj.exe"), "evilgpj.exe");
        assert_eq!(safe_filename("line\nbreak\u{7}.png"), "linebreak.png");
        let long = format!("{}.jpeg", "é".repeat(300));
        let safe = safe_filename(&long);
        assert!(
            safe.len() <= NAME_MAX - NAME_ROOM && safe.ends_with(".jpeg"),
            "{}",
            safe.len()
        );
    }

    #[test]
    fn a_new_original_is_downloaded_checked_and_recorded() {
        let mut f = Fixture::new();
        let item = item("a", "IMG_0001.HEIC", b"the original bytes");
        let (fetched, asked) = f.fetch(&item, b"the original bytes");
        let fetched = fetched.unwrap();
        assert!(asked && fetched.downloaded);
        assert_eq!(fetched.path, f.dir().join("IMG_0001.HEIC"));
        assert_eq!(std::fs::read(&fetched.path).unwrap(), b"the original bytes");
        assert_eq!(f.recorded("a"), Some(fetched.path.clone()));
        assert_eq!(f.names(), ["IMG_0001.HEIC"], "no temporary file is left");
        // Readable as the umask allows, not private as a temporary file is.
        let mode = std::fs::metadata(&fetched.path).unwrap().permissions().mode();
        assert_ne!(mode & 0o044, 0, "{mode:o}");

        // Asked again, the recorded file answers.
        let (again, asked) = f.fetch(&item, b"");
        assert_eq!(
            (again.unwrap(), asked),
            (
                Fetched {
                    path: fetched.path,
                    downloaded: false
                },
                false
            )
        );
    }

    #[test]
    fn a_file_with_the_same_name_size_and_sha1_is_already_here() {
        // As iCloud Photos' download of the same photo would be.
        let mut f = Fixture::new();
        let there = f.put("IMG_0001.HEIC", b"same photo");
        let (fetched, asked) = f.fetch(&item("a", "IMG_0001.HEIC", b"same photo"), b"");
        assert_eq!(
            fetched.unwrap(),
            Fetched {
                path: there.clone(),
                downloaded: false
            }
        );
        assert!(!asked, "nothing was downloaded");
        assert_eq!(f.recorded("a"), Some(there));
        assert_eq!(f.names(), ["IMG_0001.HEIC"]);
    }

    #[test]
    fn a_file_with_the_same_name_and_size_but_other_bytes_is_never_replaced() {
        let mut f = Fixture::new();
        let theirs = f.put("IMG_0001.HEIC", b"other photo");
        let (fetched, asked) = f.fetch(&item("a", "IMG_0001.HEIC", b"mine, same!"), b"mine, same!");
        let fetched = fetched.unwrap();
        assert!(asked && fetched.downloaded);
        assert_eq!(fetched.path, f.dir().join("IMG_0001 (2).HEIC"));
        assert_eq!(std::fs::read(&theirs).unwrap(), b"other photo");
        assert_eq!(std::fs::read(&fetched.path).unwrap(), b"mine, same!");
        assert_eq!(f.names(), ["IMG_0001 (2).HEIC", "IMG_0001.HEIC"]);
    }

    #[test]
    fn a_taken_name_gets_the_next_number_and_a_numbered_copy_is_recognised() {
        let mut f = Fixture::new();
        f.put("IMG_0001.HEIC", b"somebody else's, longer");
        f.put("IMG_0001 (2).HEIC", b"and another one");
        let mine = item("a", "IMG_0001.HEIC", b"mine");
        let (fetched, _) = f.fetch(&mine, b"mine");
        let path = fetched.unwrap().path;
        assert_eq!(path, f.dir().join("IMG_0001 (3).HEIC"));

        // The catalog lost the record: the numbered file is found, not fetched again.
        f.cat.set_path("a", None).unwrap();
        let (fetched, asked) = f.fetch(&mine, b"");
        assert_eq!(
            fetched.unwrap(),
            Fetched {
                path,
                downloaded: false
            }
        );
        assert!(!asked);
        assert_eq!(f.names().len(), 3);
    }

    #[test]
    fn the_same_bytes_under_another_name_are_already_here() {
        let mut f = Fixture::new();
        let renamed = f.put("holiday.heic", b"same photo");
        // Same size, other bytes; a hidden file with the bytes; a link to them.
        f.put("decoy.heic", b"not the one");
        f.put(".hidden", b"same photo");
        std::os::unix::fs::symlink(&renamed, f.dir().join("a-link.heic")).unwrap();
        let (fetched, asked) = f.fetch(&item("a", "IMG_0001.HEIC", b"same photo"), b"");
        assert_eq!(
            fetched.unwrap(),
            Fetched {
                path: renamed,
                downloaded: false
            }
        );
        assert!(!asked);
    }

    #[test]
    fn without_a_sha1_name_and_size_decide_unless_another_item_has_the_file() {
        let mut f = Fixture::new();
        let there = f.put("clip.mp4", b"12345");
        let mut first = item("a", "clip.mp4", b"12345");
        first.dedup_key = "a".into();
        let mut second = item("b", "clip.mp4", b"54321");
        second.dedup_key = "b".into();

        let (fetched, asked) = f.fetch(&first, b"");
        assert_eq!(
            (fetched.unwrap().path, asked),
            (there.clone(), false),
            "iCloud Photos' rule"
        );
        // The file is the first item's now: the second downloads beside it.
        let (fetched, asked) = f.fetch(&second, b"54321");
        assert_eq!((fetched.unwrap().path, asked), (f.dir().join("clip (2).mp4"), true));
        assert_eq!(std::fs::read(&there).unwrap(), b"12345");
        // A size that differs is not it either.
        let mut third = item("c", "clip.mp4", b"123456");
        third.dedup_key = "c".into();
        let (fetched, asked) = f.fetch(&third, b"123456");
        assert_eq!((fetched.unwrap().path, asked), (f.dir().join("clip (3).mp4"), true));
    }

    #[test]
    fn a_download_that_is_not_the_listed_file_is_refused_and_leaves_nothing() {
        let mut f = Fixture::new();
        let item = item("a", "IMG_0001.HEIC", b"the original bytes");
        // Other bytes of the same length, then too few.
        for served in [&b"THE ORIGINAL BYTES"[..], b"the orig"] {
            let (fetched, asked) = f.fetch(&item, served);
            assert!(asked);
            assert!(matches!(fetched, Err(Error::Checksum(_))), "{fetched:?}");
            assert!(f.names().is_empty(), "{:?}", f.names());
            assert_eq!(f.recorded("a"), None);
        }
        // A download that fails midway leaves nothing either.
        let row = f.add(&item);
        let failed = f.library.fetch(&f.cat, &row, |sink| {
            sink(b"the ")?;
            Err(Error::Other("the connection dropped".into()))
        });
        assert!(matches!(failed, Err(Error::Other(_))));
        assert!(f.names().is_empty());
    }

    #[test]
    fn a_deleted_file_is_fetched_again_only_when_asked() {
        let mut f = Fixture::new();
        let item = item("a", "IMG_0001.HEIC", b"bytes");
        let (fetched, _) = f.fetch(&item, b"bytes");
        let path = fetched.unwrap().path;
        std::fs::remove_file(&path).unwrap();
        // The catalog still names the file; it is simply not there.
        assert_eq!(f.cat.missing_originals(f.library.root()).unwrap(), ["a"]);
        let (fetched, asked) = f.fetch(&item, b"bytes");
        assert_eq!((fetched.unwrap(), asked), (Fetched { path, downloaded: true }, true));
    }

    #[test]
    fn a_file_recorded_in_another_folder_does_not_count_for_this_one() {
        let mut f = Fixture::new();
        let item = item("a", "IMG_0001.HEIC", b"bytes");
        let elsewhere = tempfile::tempdir().unwrap();
        let other = elsewhere.path().join("IMG_0001.HEIC");
        std::fs::write(&other, b"bytes").unwrap();
        f.add(&item);
        f.cat.set_path("a", Some(&other)).unwrap();
        let (fetched, asked) = f.fetch(&item, b"bytes");
        assert_eq!((fetched.unwrap().path, asked), (f.dir().join("IMG_0001.HEIC"), true));
        assert!(other.exists());
    }

    #[test]
    fn only_old_temporary_files_of_this_tool_are_swept() {
        let f = Fixture::new();
        let old = f.put(".google-photos-abc123.part", b"half");
        let theirs = f.put(".icloud-photos-abc123.part", b"half");
        let photo = f.put("IMG_0001.HEIC", b"photo");
        assert_eq!(sweep_temporaries(&f.dir(), Duration::from_secs(3600)), 0, "too young");
        assert_eq!(sweep_temporaries(&f.dir(), Duration::ZERO), 1);
        assert!(!old.exists() && theirs.exists() && photo.exists());
    }
}
