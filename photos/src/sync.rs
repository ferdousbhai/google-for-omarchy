//! Bring the catalog up to date with Google.
//!
//! The first sync lists the whole library: one answer with a sync token and
//! a first page, then further pages by resume token. Every later sync asks
//! what changed since the stored sync token. The order of the calls is
//! gpmc's `update_cache`, with one difference: a listing of changes that
//! runs over several pages keeps its new sync token aside until the last
//! page is stored, so a sync stopped midway asks for those changes again
//! instead of losing the pages it had not reached.
//!
//! Every answer is stored in one transaction together with the token that
//! follows it, so a sync that is killed goes on where it stopped. (gpmc asks
//! for the changes once more inside a resumed first listing; here the sync
//! that follows every first listing does that.)

use crate::api::Api;
use crate::catalog::{Applied, Catalog, LAST_SYNC, LISTED, LISTING, NEXT_SYNC_TOKEN, RESUME_TOKEN, SYNC_TOKEN};
use crate::library::{Page, parse_page};
use crate::{Error, Result};

/// A listing of changes that keeps saying there is more is cut off here, as gpmc does.
const MAX_ROUNDS: usize = 10;
/// More pages than any library has: a server that never ends a listing is given up on.
const MAX_PAGES: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The whole library was listed.
    Full,
    /// Only what changed since the last sync.
    Incremental,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Full => "full",
            Mode::Incremental => "incremental",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub mode: Mode,
    /// Items added or updated.
    pub items: usize,
    /// Items that left the library: gone at Google, or moved to its trash.
    pub removed: usize,
    /// Answers fetched.
    pub pages: usize,
    /// Entries of the listing that did not read as an item (none had a
    /// media key) and were left out.
    pub skipped: usize,
}

impl Report {
    fn add(&mut self, applied: Applied) {
        self.items += applied.items;
        self.removed += applied.removed;
        self.pages += 1;
    }
}

fn read(body: Vec<u8>) -> Result<Page> {
    parse_page(&body)
        .map_err(|e| Error::Session(google_session::Error::BadResponse(format!("the library listing: {e}"))))
}

fn token(cat: &Catalog, key: &str) -> Result<String> {
    Ok(cat.meta(key)?.unwrap_or_default())
}

struct Run<'a> {
    api: &'a Api,
    cat: &'a mut Catalog,
    report: Report,
    progress: &'a dyn Fn(&Report),
}

impl Run<'_> {
    /// Stores `page` and whatever `tokens` sets, all or nothing.
    fn store(&mut self, page: &Page, tokens: impl FnOnce(&Catalog) -> Result<()>) -> Result<()> {
        let applied = self.cat.transaction(|cat| {
            let applied = cat.apply(page)?;
            tokens(cat)?;
            Ok(applied)
        })?;
        self.report.add(applied);
        self.report.skipped += page.skipped;
        (self.progress)(&self.report);
        Ok(())
    }

    /// Fetches and stores pages from `resume_token` until one has no successor.
    fn pages(&mut self, mut resume_token: String, fetch: impl Fn(&Api, &str) -> Result<Vec<u8>>) -> Result<()> {
        for _ in 0..MAX_PAGES {
            if resume_token.is_empty() {
                return Ok(());
            }
            let page = read(fetch(self.api, &resume_token)?)?;
            if page.resume_token == resume_token {
                return Err(Error::Other("Google repeated a page of the listing".into()));
            }
            self.store(&page, |cat| cat.set_meta(RESUME_TOKEN, Some(&page.resume_token)))?;
            resume_token = page.resume_token;
        }
        Err(Error::Other("the library listing did not end".into()))
    }

    /// The first listing of the whole library, or the rest of one that was
    /// stopped. Its sync token is from before the listing began, so what
    /// changed while it ran comes with the changes asked for next.
    fn first_listing(&mut self) -> Result<()> {
        if token(self.cat, SYNC_TOKEN)?.is_empty() {
            // A new listing: rows it does not see are dropped at its end.
            let listing = self.cat.listing()? + 1;
            self.cat.set_meta(LISTING, Some(&listing.to_string()))?;
            let page = read(self.api.library_state("")?)?;
            if page.sync_token.is_empty() {
                return Err(Error::Session(google_session::Error::BadResponse(
                    "the library listing came without a sync token".into(),
                )));
            }
            self.store(&page, |cat| {
                cat.set_meta(SYNC_TOKEN, Some(&page.sync_token))?;
                cat.set_meta(RESUME_TOKEN, Some(&page.resume_token))
            })?;
        }
        let resume_token = token(self.cat, RESUME_TOKEN)?;
        self.pages(resume_token, Api::library_page_init)?;

        let gone = self.cat.transaction(|cat| {
            let gone = cat.forget_unlisted()?;
            cat.set_meta(LISTED, Some("1"))?;
            Ok(gone)
        })?;
        self.report.removed += gone;
        Ok(())
    }

    /// The pages left of a listing of changes, then its sync token.
    fn finish_changes(&mut self, resume_token: String, sync_token: &str) -> Result<()> {
        self.pages(resume_token, |api, resume| api.library_page(resume, sync_token))?;
        self.cat.transaction(|cat| {
            if let Some(next) = cat.meta(NEXT_SYNC_TOKEN)? {
                cat.set_meta(SYNC_TOKEN, Some(&next))?;
            }
            cat.set_meta(NEXT_SYNC_TOKEN, None)?;
            cat.set_meta(RESUME_TOKEN, None)
        })
    }

    /// What changed since the stored sync token.
    fn changes(&mut self) -> Result<()> {
        // A listing of changes that was stopped between its pages.
        let resume_token = token(self.cat, RESUME_TOKEN)?;
        if !resume_token.is_empty() {
            let sync_token = token(self.cat, SYNC_TOKEN)?;
            self.finish_changes(resume_token, &sync_token)?;
        }
        for _ in 0..MAX_ROUNDS {
            let sync_token = token(self.cat, SYNC_TOKEN)?;
            let page = read(self.api.library_state(&sync_token)?)?;
            // Google sends a token with every answer; without one the old
            // one still stands.
            let next = if page.sync_token.is_empty() {
                sync_token.clone()
            } else {
                page.sync_token.clone()
            };
            self.store(&page, |cat| {
                cat.set_meta(NEXT_SYNC_TOKEN, Some(&next))?;
                cat.set_meta(RESUME_TOKEN, Some(&page.resume_token))
            })?;
            self.finish_changes(page.resume_token.clone(), &sync_token)?;
            // More is waiting only if the token moved; the same token again
            // would be the same answer again.
            if !page.more || next == sync_token {
                break;
            }
        }
        Ok(())
    }
}

/// Syncs once. `full` forgets the stored tokens first, so the whole library
/// is listed again; rows that listing does not see are dropped, and every
/// row that stays keeps where its original was saved.
pub fn run(api: &Api, cat: &mut Catalog, full: bool, progress: &dyn Fn(&Report)) -> Result<Report> {
    if full {
        cat.transaction(|cat| {
            for key in [SYNC_TOKEN, NEXT_SYNC_TOKEN, RESUME_TOKEN, LISTED] {
                cat.set_meta(key, None)?;
            }
            Ok(())
        })?;
    }
    let listed = cat.meta(LISTED)?.is_some();
    let mut run = Run {
        api,
        cat,
        report: Report {
            mode: if listed { Mode::Incremental } else { Mode::Full },
            items: 0,
            removed: 0,
            pages: 0,
            skipped: 0,
        },
        progress,
    };
    if !listed {
        run.first_listing()?;
    }
    run.changes()?;
    let report = run.report;
    cat.set_meta(LAST_SYNC, Some(&icloud_session::time::now_secs().to_string()))?;
    Ok(report)
}
