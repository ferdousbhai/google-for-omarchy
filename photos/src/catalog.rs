//! The local catalog: one SQLite file with a row per item of the library,
//! where its original was saved, and the tokens the next sync goes on from.
//!
//! Items in Google's trash keep their row (`trashed`), so a later listing
//! that restores one only clears the mark; an item Google reports as gone
//! loses its row. Neither touches a downloaded file.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

use crate::Result;
use crate::library::{Item, PHOTO, Page, VIDEO};

/// Asks for what changed since the last finished listing.
pub const SYNC_TOKEN: &str = "sync_token";
/// The sync token a listing of changes will end on, kept apart until its
/// last page is in: stopped midway, the listing is asked for again.
pub const NEXT_SYNC_TOKEN: &str = "next_sync_token";
/// The next page of a listing that has not finished.
pub const RESUME_TOKEN: &str = "resume_token";
/// Set once the whole library has been listed.
pub const LISTED: &str = "listed";
/// Counts whole-library listings; a row carries the one that last saw it.
pub const LISTING: &str = "listing";
pub const LAST_SYNC: &str = "last_sync";

const SCHEMA: i64 = 1;

const COLUMNS: &str = "id, file_name, dedup_key, kind, size, taken, tz_offset, uploaded, trashed, archived, favorite,
    locked, original_quality, canonical, origin, content_version, width, height, duration, remote_url, latitude,
    longitude, place, make, model, aperture, shutter_speed, iso, focal_length, edited, motion_photo";

/// An item with where its original is on this computer, if it was saved.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub item: Item,
    pub local_path: Option<PathBuf>,
}

impl Row {
    pub fn kind(&self) -> &'static str {
        match self.item.kind {
            VIDEO => "video",
            _ => "photo",
        }
    }

    /// The recorded file, when it is still there.
    pub fn existing(&self) -> Option<&PathBuf> {
        self.local_path.as_ref().filter(|p| p.is_file())
    }
}

/// What `list` narrows by; everything here is answered by the catalog alone.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// Taken at or after this many Unix seconds.
    pub since: Option<i64>,
    /// Taken before this many Unix seconds.
    pub until: Option<i64>,
    /// [`PHOTO`] or [`VIDEO`].
    pub kind: Option<i64>,
    pub favorites: bool,
    pub archived: bool,
    /// The trash instead of the library.
    pub trashed: bool,
    /// In the file name or the place, whatever the letters' case.
    pub text: Option<String>,
    pub limit: Option<usize>,
}

/// What applying one answer changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Applied {
    /// Items added or updated that are in the library.
    pub items: usize,
    /// Items that were in the library and left it: gone, or moved to the trash.
    pub removed: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub items: i64,
    pub photos: i64,
    pub videos: i64,
    pub trashed: i64,
    pub bytes: i64,
}

pub struct Catalog {
    conn: Connection,
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok(Row {
        item: Item {
            media_key: r.get(0)?,
            file_name: r.get(1)?,
            dedup_key: r.get(2)?,
            kind: r.get(3)?,
            size: r.get(4)?,
            taken: r.get(5)?,
            tz_offset: r.get(6)?,
            uploaded: r.get(7)?,
            trashed: r.get(8)?,
            archived: r.get(9)?,
            favorite: r.get(10)?,
            locked: r.get(11)?,
            original_quality: r.get(12)?,
            canonical: r.get(13)?,
            origin: r.get(14)?,
            content_version: r.get(15)?,
            width: r.get(16)?,
            height: r.get(17)?,
            duration: r.get(18)?,
            remote_url: r.get(19)?,
            latitude: r.get(20)?,
            longitude: r.get(21)?,
            place: r.get(22)?,
            make: r.get(23)?,
            model: r.get(24)?,
            aperture: r.get(25)?,
            shutter_speed: r.get(26)?,
            iso: r.get(27)?,
            focal_length: r.get(28)?,
            edited: r.get(29)?,
            motion_photo: r.get(30)?,
        },
        local_path: r.get::<_, Option<String>>(31)?.map(PathBuf::from),
    })
}

impl Catalog {
    pub fn open(path: &Path) -> Result<Catalog> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Catalog> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Catalog> {
        // A sync and a download may write at once: wait for the other.
        conn.busy_timeout(Duration::from_secs(30))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > SCHEMA {
            return Err(crate::Error::Other(format!(
                "the catalog was written by a newer google-photos (schema {version})"
            )));
        }
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS items (
                id TEXT PRIMARY KEY,
                file_name TEXT NOT NULL,
                dedup_key TEXT NOT NULL,
                kind INTEGER NOT NULL,
                size INTEGER NOT NULL,
                taken INTEGER NOT NULL,
                tz_offset INTEGER,
                uploaded INTEGER NOT NULL,
                trashed INTEGER NOT NULL,
                archived INTEGER NOT NULL,
                favorite INTEGER NOT NULL,
                locked INTEGER NOT NULL,
                original_quality INTEGER NOT NULL,
                canonical INTEGER NOT NULL,
                origin TEXT NOT NULL,
                content_version INTEGER NOT NULL,
                width INTEGER,
                height INTEGER,
                duration INTEGER,
                remote_url TEXT NOT NULL,
                latitude REAL,
                longitude REAL,
                place TEXT,
                make TEXT,
                model TEXT,
                aperture REAL,
                shutter_speed REAL,
                iso INTEGER,
                focal_length REAL,
                edited INTEGER NOT NULL,
                motion_photo INTEGER NOT NULL,
                local_path TEXT,
                listing INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS items_taken ON items (trashed, taken DESC);
            CREATE INDEX IF NOT EXISTS items_local_path ON items (local_path) WHERE local_path IS NOT NULL;
            CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            PRAGMA user_version = 1;",
        )?;
        Ok(Catalog { conn })
    }

    /// Runs `f` in one transaction: all of it is stored, or none.
    pub fn transaction<T>(&mut self, f: impl FnOnce(&Catalog) -> Result<T>) -> Result<T> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        match f(self) {
            Ok(v) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(v)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    /// Stores `value`; `None` or an empty one forgets the key.
    pub fn set_meta(&self, key: &str, value: Option<&str>) -> Result<()> {
        match value.filter(|v| !v.is_empty()) {
            Some(v) => self.conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, v],
            )?,
            None => self.conn.execute("DELETE FROM meta WHERE key = ?1", [key])?,
        };
        Ok(())
    }

    pub fn listing(&self) -> Result<i64> {
        Ok(self.meta(LISTING)?.and_then(|v| v.parse().ok()).unwrap_or(0))
    }

    /// Is the item in the library as the catalog has it (there, and not in the trash)?
    fn visible(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT trashed = 0 FROM items WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .unwrap_or(false))
    }

    /// Adds or updates an item, keeping where its original was saved.
    pub fn upsert(&self, i: &Item, listing: i64) -> Result<()> {
        self.conn
            .prepare_cached(&format!(
                "INSERT INTO items ({COLUMNS}, listing) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                    ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32)
                 ON CONFLICT(id) DO UPDATE SET
                    file_name = excluded.file_name, dedup_key = excluded.dedup_key, kind = excluded.kind,
                    size = excluded.size, taken = excluded.taken, tz_offset = excluded.tz_offset,
                    uploaded = excluded.uploaded, trashed = excluded.trashed, archived = excluded.archived,
                    favorite = excluded.favorite, locked = excluded.locked,
                    original_quality = excluded.original_quality, canonical = excluded.canonical,
                    origin = excluded.origin, content_version = excluded.content_version, width = excluded.width,
                    height = excluded.height, duration = excluded.duration, remote_url = excluded.remote_url,
                    latitude = excluded.latitude, longitude = excluded.longitude, place = excluded.place,
                    make = excluded.make, model = excluded.model, aperture = excluded.aperture,
                    shutter_speed = excluded.shutter_speed, iso = excluded.iso, focal_length = excluded.focal_length,
                    edited = excluded.edited, motion_photo = excluded.motion_photo, listing = excluded.listing"
            ))?
            .execute(params![
                i.media_key,
                i.file_name,
                i.dedup_key,
                i.kind,
                i.size,
                i.taken,
                i.tz_offset,
                i.uploaded,
                i.trashed,
                i.archived,
                i.favorite,
                i.locked,
                i.original_quality,
                i.canonical,
                i.origin,
                i.content_version,
                i.width,
                i.height,
                i.duration,
                i.remote_url,
                i.latitude,
                i.longitude,
                i.place,
                i.make,
                i.model,
                i.aperture,
                i.shutter_speed,
                i.iso,
                i.focal_length,
                i.edited,
                i.motion_photo,
                listing,
            ])?;
        Ok(())
    }

    /// Stores one answer's items and removals. Call it inside a transaction
    /// with the tokens that answer came with.
    pub fn apply(&self, page: &Page) -> Result<Applied> {
        let listing = self.listing()?;
        let mut applied = Applied::default();
        for item in &page.items {
            let was_visible = self.visible(&item.media_key)?;
            self.upsert(item, listing)?;
            if item.trashed == 0 {
                applied.items += 1;
            } else if was_visible {
                applied.removed += 1;
            }
        }
        for id in &page.removed {
            let was_visible = self.visible(id)?;
            self.conn.execute("DELETE FROM items WHERE id = ?1", [id])?;
            applied.removed += usize::from(was_visible);
        }
        Ok(applied)
    }

    /// Drops the rows a whole-library listing did not see: they left the
    /// library while nothing was syncing. Returns how many were in the library.
    pub fn forget_unlisted(&self) -> Result<usize> {
        let listing = self.listing()?;
        let gone: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM items WHERE listing != ?1 AND trashed = 0",
            [listing],
            |r| r.get(0),
        )?;
        self.conn.execute("DELETE FROM items WHERE listing != ?1", [listing])?;
        Ok(gone as usize)
    }

    pub fn get(&self, id: &str) -> Result<Option<Row>> {
        Ok(self
            .conn
            .prepare_cached(&format!("SELECT {COLUMNS}, local_path FROM items WHERE id = ?1"))?
            .query_row([id], row)
            .optional()?)
    }

    /// Items newest first, narrowed by `filter`.
    pub fn list(&self, filter: &Filter) -> Result<Vec<Row>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {COLUMNS}, local_path FROM items
             WHERE (trashed != 0) = ?1
               AND (?2 IS NULL OR taken >= ?2) AND (?3 IS NULL OR taken < ?3)
               AND (?4 IS NULL OR kind = ?4) AND (?5 = 0 OR favorite) AND (?6 = 0 OR archived)
             ORDER BY taken DESC, id"
        ))?;
        let needle = filter.text.as_ref().map(|t| t.to_lowercase());
        let rows = st.query_map(
            params![
                filter.trashed,
                filter.since.map(|s| s.saturating_mul(1000)),
                filter.until.map(|s| s.saturating_mul(1000)),
                filter.kind,
                filter.favorites,
                filter.archived,
            ],
            row,
        )?;
        let mut out = Vec::new();
        for r in rows {
            let r = r?;
            let matches = needle.as_ref().is_none_or(|n| {
                r.item.file_name.to_lowercase().contains(n)
                    || r.item.place.as_ref().is_some_and(|p| p.to_lowercase().contains(n))
            });
            if matches {
                out.push(r);
                if filter.limit.is_some_and(|l| out.len() >= l) {
                    break;
                }
            }
        }
        Ok(out)
    }

    pub fn counts(&self) -> Result<Counts> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(SUM(trashed = 0), 0), COALESCE(SUM(trashed = 0 AND kind = ?1), 0),
                    COALESCE(SUM(trashed = 0 AND kind = ?2), 0), COALESCE(SUM(trashed != 0), 0),
                    COALESCE(SUM(CASE WHEN trashed = 0 THEN size ELSE 0 END), 0)
             FROM items",
            [PHOTO, VIDEO],
            |r| {
                Ok(Counts {
                    items: r.get(0)?,
                    photos: r.get(1)?,
                    videos: r.get(2)?,
                    trashed: r.get(3)?,
                    bytes: r.get(4)?,
                })
            },
        )?)
    }

    /// Items of the library whose original is not in `library`: never
    /// downloaded, its file gone, or saved somewhere else. Newest first.
    pub fn missing_originals(&self, library: &Path) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT id, local_path FROM items WHERE trashed = 0 AND remote_url != '' ORDER BY taken DESC, id",
        )?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?;
        let mut out = Vec::new();
        for r in rows {
            let (id, path) = r?;
            let here = path
                .map(PathBuf::from)
                .is_some_and(|p| p.starts_with(library) && p.is_file());
            if !here {
                out.push(id);
            }
        }
        Ok(out)
    }

    /// How many items of the library have their original on disk.
    pub fn downloaded(&self) -> Result<usize> {
        let mut st = self
            .conn
            .prepare("SELECT local_path FROM items WHERE trashed = 0 AND local_path IS NOT NULL")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        let mut n = 0;
        for path in rows {
            n += usize::from(Path::new(&path?).is_file());
        }
        Ok(n)
    }

    pub fn set_path(&self, id: &str, path: Option<&Path>) -> Result<()> {
        self.conn.execute(
            "UPDATE items SET local_path = ?2 WHERE id = ?1",
            params![id, path.map(|p| p.to_string_lossy().into_owned())],
        )?;
        Ok(())
    }

    /// Is `path` recorded as the original of an item other than `id`?
    pub fn path_taken(&self, path: &Path, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM items WHERE local_path = ?1 AND id != ?2)")?
            .query_row(params![path.to_string_lossy(), id], |r| r.get(0))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, taken_secs: i64) -> Item {
        Item {
            media_key: id.into(),
            file_name: format!("{id}.jpg"),
            dedup_key: id.into(),
            kind: PHOTO,
            size: 10,
            taken: taken_secs * 1000,
            origin: "self".into(),
            remote_url: format!("https://lh3.googleusercontent.com/{id}"),
            ..Item::default()
        }
    }

    fn page(items: Vec<Item>, removed: &[&str]) -> Page {
        Page {
            items,
            removed: removed.iter().map(|s| s.to_string()).collect(),
            ..Page::default()
        }
    }

    fn ids(cat: &Catalog, filter: &Filter) -> Vec<String> {
        cat.list(filter)
            .unwrap()
            .into_iter()
            .map(|r| r.item.media_key)
            .collect()
    }

    #[test]
    fn an_update_keeps_the_saved_path_and_every_field_round_trips() {
        let cat = Catalog::open_in_memory().unwrap();
        let mut a = Item {
            tz_offset: Some(-3_600_000),
            width: Some(4),
            height: Some(3),
            latitude: Some(1.5),
            longitude: Some(-2.5),
            place: Some("Place".into()),
            make: Some("Maker".into()),
            model: Some("Model".into()),
            aperture: Some(1.8),
            shutter_speed: Some(0.01),
            iso: Some(50),
            focal_length: Some(4.2),
            favorite: true,
            original_quality: true,
            canonical: true,
            edited: true,
            content_version: 2,
            uploaded: 5,
            ..item("a", 100)
        };
        cat.apply(&page(vec![a.clone()], &[])).unwrap();
        assert_eq!(cat.get("a").unwrap().unwrap().item, a);
        cat.set_path("a", Some(Path::new("/x/a.jpg"))).unwrap();
        a.file_name = "renamed.jpg".into();
        a.favorite = false;
        cat.apply(&page(vec![a.clone()], &[])).unwrap();
        let row = cat.get("a").unwrap().unwrap();
        assert_eq!(row.item, a);
        assert_eq!(row.local_path.as_deref(), Some(Path::new("/x/a.jpg")));
        assert!(cat.path_taken(Path::new("/x/a.jpg"), "b").unwrap());
        assert!(!cat.path_taken(Path::new("/x/a.jpg"), "a").unwrap());
        assert_eq!(cat.get("nope").unwrap(), None);
    }

    #[test]
    fn trashing_and_removal_leave_the_library_and_are_counted_once() {
        let cat = Catalog::open_in_memory().unwrap();
        let applied = cat
            .apply(&page(vec![item("a", 1), item("b", 2), item("c", 3)], &[]))
            .unwrap();
        assert_eq!(applied, Applied { items: 3, removed: 0 });

        let trashed = Item {
            trashed: 9,
            ..item("b", 2)
        };
        // b moves to the trash, c is gone, and so is one the catalog never had.
        let applied = cat.apply(&page(vec![trashed.clone()], &["c", "never"])).unwrap();
        assert_eq!(applied, Applied { items: 0, removed: 2 });
        assert_eq!(ids(&cat, &Filter::default()), ["a"]);
        let in_trash = Filter {
            trashed: true,
            ..Filter::default()
        };
        assert_eq!(ids(&cat, &in_trash), ["b"]);
        assert_eq!(cat.get("c").unwrap(), None);
        // The same answer again changes nothing more.
        let applied = cat.apply(&page(vec![trashed], &["c"])).unwrap();
        assert_eq!(applied, Applied::default());
        // Restored from the trash, it is back.
        let applied = cat.apply(&page(vec![item("b", 2)], &[])).unwrap();
        assert_eq!(applied, Applied { items: 1, removed: 0 });
        assert_eq!(ids(&cat, &Filter::default()), ["b", "a"]);
        let counts = cat.counts().unwrap();
        assert_eq!(
            (counts.items, counts.photos, counts.trashed, counts.bytes),
            (2, 2, 0, 20)
        );
    }

    #[test]
    fn filters_narrow_by_date_kind_marks_and_text() {
        let cat = Catalog::open_in_memory().unwrap();
        let video = Item {
            kind: VIDEO,
            file_name: "Clip.MP4".into(),
            ..item("v", 300)
        };
        let favorite = Item {
            favorite: true,
            place: Some("Çeşme Harbour".into()),
            ..item("f", 200)
        };
        let archived = Item {
            archived: true,
            ..item("r", 100)
        };
        cat.apply(&page(vec![video, favorite, archived], &[])).unwrap();
        let with = |f: Filter| ids(&cat, &f);
        assert_eq!(with(Filter::default()), ["v", "f", "r"]);
        assert_eq!(
            with(Filter {
                since: Some(200),
                ..Filter::default()
            }),
            ["v", "f"]
        );
        assert_eq!(
            with(Filter {
                since: Some(100),
                until: Some(300),
                ..Filter::default()
            }),
            ["f", "r"]
        );
        assert_eq!(
            with(Filter {
                kind: Some(VIDEO),
                ..Filter::default()
            }),
            ["v"]
        );
        assert_eq!(
            with(Filter {
                favorites: true,
                ..Filter::default()
            }),
            ["f"]
        );
        assert_eq!(
            with(Filter {
                archived: true,
                ..Filter::default()
            }),
            ["r"]
        );
        for (text, expected) in [
            ("clip", vec!["v"]),
            ("çEŞME", vec!["f"]),
            (".jpg", vec!["f", "r"]),
            ("zz", vec![]),
        ] {
            let found = with(Filter {
                text: Some(text.into()),
                ..Filter::default()
            });
            assert_eq!(found, expected, "{text}");
        }
        assert_eq!(
            with(Filter {
                limit: Some(2),
                ..Filter::default()
            }),
            ["v", "f"]
        );
    }

    #[test]
    fn a_whole_listing_forgets_what_it_did_not_see() {
        let mut cat = Catalog::open_in_memory().unwrap();
        cat.apply(&page(vec![item("a", 1), item("b", 2)], &[])).unwrap();
        cat.set_path("a", Some(Path::new("/x/a.jpg"))).unwrap();
        cat.set_meta(LISTING, Some("1")).unwrap();
        let gone = cat
            .transaction(|cat| {
                cat.apply(&page(vec![item("a", 1)], &[]))?;
                cat.forget_unlisted()
            })
            .unwrap();
        assert_eq!(gone, 1);
        assert_eq!(ids(&cat, &Filter::default()), ["a"]);
        assert!(cat.get("a").unwrap().unwrap().local_path.is_some());
    }

    #[test]
    fn missing_originals_are_those_with_no_file_in_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open_in_memory().unwrap();
        let trashed = Item {
            trashed: 1,
            ..item("t", 4)
        };
        cat.apply(&page(vec![item("a", 1), item("b", 2), item("c", 3), trashed], &[]))
            .unwrap();
        let here = dir.path().join("a.jpg");
        std::fs::write(&here, b"x").unwrap();
        cat.set_path("a", Some(&here)).unwrap();
        // Recorded, but the file is gone.
        cat.set_path("b", Some(&dir.path().join("b.jpg"))).unwrap();
        assert_eq!(cat.missing_originals(dir.path()).unwrap(), ["c", "b"]);
        assert_eq!(cat.downloaded().unwrap(), 1);
        // Another folder has none of them.
        assert_eq!(cat.missing_originals(Path::new("/elsewhere")).unwrap(), ["c", "b", "a"]);
    }

    #[test]
    fn meta_values_are_stored_replaced_and_forgotten() {
        let mut cat = Catalog::open_in_memory().unwrap();
        assert_eq!(cat.meta(SYNC_TOKEN).unwrap(), None);
        cat.set_meta(SYNC_TOKEN, Some("one")).unwrap();
        cat.set_meta(SYNC_TOKEN, Some("two")).unwrap();
        assert_eq!(cat.meta(SYNC_TOKEN).unwrap().as_deref(), Some("two"));
        cat.set_meta(SYNC_TOKEN, Some("")).unwrap();
        assert_eq!(cat.meta(SYNC_TOKEN).unwrap(), None);
        // A failed transaction stores nothing.
        let failed: Result<()> = cat.transaction(|cat| {
            cat.set_meta(SYNC_TOKEN, Some("three"))?;
            Err(crate::Error::Other("stop".into()))
        });
        assert!(failed.is_err());
        assert_eq!(cat.meta(SYNC_TOKEN).unwrap(), None);
    }
}
