//! `google-photos <command>`: the library from a terminal, or for an agent.
//!
//! Output follows the contract every product shares
//! ([`icloud_session::output`]): text on a terminal, the JSON envelope
//! `{"ok":true,"data","summary"}` when piped, and `--json`/`--styled`/
//! `--quiet`/`--ids-only`/`--count` to choose. A failure in a machine mode
//! is `{"ok":false,"error":{"code","message","hint"?}}` on one line of
//! stderr; in text mode `error:`/`hint:` lines on stderr. Stdout holds only
//! results; progress goes to stderr.
//!
//! Exit codes: 0, and 1 for any failure, including some items of a
//! `download` failing (the data still lists every item, each failed one with
//! its `error`) and `status` while signed out. The error's `code` says which
//! failure it was. The command names, flags and JSON shapes are iCloud
//! Photos' wherever the two do the same thing.

use std::io::IsTerminal;
use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use icloud_session::cli::EXIT_ERROR;
use icloud_session::output::{self, CliError, Mode as OutMode, OutputFlags, Response};
use icloud_session::time::{days_from_civil, rfc3339};
use serde_json::{Value, json};

use crate::api::Api;
use crate::catalog::{Catalog, Filter, LAST_SYNC, LISTED, Row};
use crate::config::{Dirs, DownloadMode, Settings, pictures};
use crate::download::{Fetched, Library, is_video};
use crate::library::{PHOTO, VIDEO};
use crate::sync::{self, Report};
use crate::{Error, write};

const AFTER_HELP: &str = "\
Output: human-readable text on a terminal, a JSON envelope
{\"ok\":true,\"data\",\"summary\"} when piped. --json forces the envelope,
--styled text, --quiet prints only the data, --ids-only one id per line
(list, info: item ids; download, trash: the items that succeeded; upload:
the new items), --count the number of results. Flags combine: ids-only >
count > quiet > json > styled. A failure is
{\"ok\":false,\"error\":{\"code\",\"message\",\"hint\"?}} on one line of
stderr, or error:/hint: lines on stderr in text mode; stdout holds only
results. Progress goes to stderr.

Exit codes: 0 ok, 1 any failure. Some items of download, upload or trash
failing also exits 1 (the data lists each item with its error), and so does
status while signed out. The error code tells failures apart:
  usage (also trash without --yes when nobody can be asked), not_found,
  in_trash, error, io;
  sign_in_required, session_rejected (run `google-session sign-in`),
    keyring_unavailable;
  offline, http, bad_response

Originals are saved in <library>/<year>/<month>/ by the time they were
taken (UTC), the folders iCloud Photos downloads into; nothing there is
ever replaced. Deleting a saved file deletes nothing at Google.";

#[derive(Parser)]
#[command(
    name = "google-photos",
    version,
    about = "Google Photos for Omarchy: list the library and download originals",
    after_help = AFTER_HELP
)]
struct Cli {
    #[command(flatten)]
    out: OutputFlags,
    /// Keep the catalog and settings under DIR, and originals in
    /// DIR/library, instead of the XDG directories and ~/Pictures.
    #[arg(long, global = true, value_name = "DIR")]
    data_dir: Option<PathBuf>,
    /// For this run, the folder originals are saved in and looked for,
    /// instead of the library folder.
    #[arg(long, global = true, value_name = "DIR")]
    dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Sign-in state, where things live, catalog counts and the last sync.
    #[command(after_help = AFTER_HELP)]
    Status,
    /// Bring the catalog up to date: everything the first time, then only what changed.
    ///
    /// With the preference `download = all`, also downloads every original
    /// that is not in the library folder.
    #[command(after_help = AFTER_HELP)]
    Sync {
        /// List the whole library again instead of only what changed.
        #[arg(long)]
        full: bool,
        /// Do not download anything, whatever the preference says.
        #[arg(long)]
        no_download: bool,
    },
    /// Photos and videos in the catalog, newest first.
    #[command(after_help = AFTER_HELP)]
    List {
        /// Only items taken at or after DATE (YYYY-MM-DD, YYYY-MM-DDTHH:MM:SS[Z], UTC, or Unix seconds).
        #[arg(long, value_name = "DATE", value_parser = parse_date)]
        since: Option<i64>,
        /// Only items taken before DATE.
        #[arg(long, value_name = "DATE", value_parser = parse_date)]
        until: Option<i64>,
        /// Only this kind.
        #[arg(long, value_enum)]
        kind: Option<KindFilter>,
        /// Only favorites.
        #[arg(long)]
        favorites: bool,
        /// Only archived items.
        #[arg(long)]
        archived: bool,
        /// The items in Google's trash instead of the library.
        #[arg(long)]
        trashed: bool,
        /// Only items with TEXT in the file name or the place, in any letter case.
        #[arg(long, value_name = "TEXT")]
        text: Option<String>,
        /// At most N items.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },
    /// Everything the catalog knows about one item.
    #[command(after_help = AFTER_HELP)]
    Info { id: String },
    /// Download originals into the library folder.
    ///
    /// In text mode prints each path as it finishes (failures on stderr).
    /// The data is one entry per id asked for, in that order: {id, path,
    /// downloaded} or {id, error, code}; downloaded is false for a file that
    /// was already in the folder. Every download is checked against the
    /// size and SHA-1 Google lists. Exits 1 if any item failed.
    #[command(after_help = AFTER_HELP)]
    Download {
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        ids: Vec<String>,
        /// Every original not in the library folder: never downloaded, or its file gone.
        #[arg(long)]
        all: bool,
        /// Allow ids of items in Google's trash.
        #[arg(long, conflicts_with = "all")]
        trashed: bool,
    },
    /// Upload photos and videos, then sync so they appear in the catalog.
    ///
    /// A file Google already has (the same bytes) is not sent again. The
    /// data is {files: [{file, id, duplicate} | {file, error}], uploaded,
    /// duplicates, failed, sync, sync_error}. Exits 1 if any file failed, or
    /// the sync afterwards did.
    #[command(after_help = AFTER_HELP)]
    Upload {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Skip the sync afterwards.
        #[arg(long)]
        no_sync: bool,
    },
    /// Move items to Google's trash (on every device); never deletes for good.
    ///
    /// Google empties its trash after 60 days; until then the Google Photos
    /// app can restore an item. Asks in text mode on a terminal; anywhere
    /// else --yes is required (a usage error otherwise). The data is [{id,
    /// trashed, already} | {id, error}]. Files saved on this computer stay.
    #[command(after_help = AFTER_HELP)]
    Trash {
        #[arg(required = true)]
        ids: Vec<String>,
        /// Do not ask; required when nobody can be asked (not a terminal, or a machine output mode).
        #[arg(long, short)]
        yes: bool,
    },
    /// Show the preferences, or change them.
    #[command(after_help = AFTER_HELP)]
    Config {
        /// Folder for downloaded originals.
        #[arg(long, value_name = "DIR")]
        library_dir: Option<PathBuf>,
        /// Download originals on demand, or all of them after every sync.
        #[arg(long, value_enum)]
        download: Option<DownloadMode>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum KindFilter {
    Photo,
    Video,
}

/// A failure: either already the contract's error object (usage, not
/// found), or a library error that [`classify`] maps.
enum Fail {
    Cli(CliError),
    Err(Error),
}

impl From<Error> for Fail {
    fn from(e: Error) -> Self {
        Fail::Err(e)
    }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail::Err(Error::Io(e))
    }
}

impl From<CliError> for Fail {
    fn from(e: CliError) -> Self {
        Fail::Cli(e)
    }
}

type Res<T> = std::result::Result<T, Fail>;

fn not_found(msg: impl Into<String>) -> CliError {
    CliError::new("not_found", EXIT_ERROR, msg)
}

/// The stable `code` of a library error: per item in a batch's data, and
/// for the whole command in [`classify`].
fn code_of(e: &Error) -> String {
    match e {
        Error::Session(e) => google_session::cli::failure(e).code,
        Error::Checksum(_) => "checksum_mismatch".into(),
        Error::Io(_) => "io".into(),
        Error::Other(_) | Error::Db(_) => "error".into(),
    }
}

/// A failure as the contract's error. Whatever google-session knows (the
/// sign-in, the network, Google's answer) reads as in every Google tool.
fn classify(fail: Fail) -> CliError {
    let e = match fail {
        Fail::Cli(e) => return e,
        Fail::Err(e) => e,
    };
    match &e {
        Error::Session(session) => {
            let error = google_session::cli::failure(session);
            match session {
                google_session::Error::Http { status: 500..=599, .. } => {
                    error.hint("Google is having trouble; try again later")
                }
                _ => error,
            }
        }
        _ => CliError::new(&code_of(&e), EXIT_ERROR, e.to_string()),
    }
}

struct Ctx {
    mode: OutMode,
    dirs: Dirs,
    settings: Settings,
    /// The folder originals go to in this run: `--dir`, else the preference.
    library: PathBuf,
}

impl Ctx {
    fn catalog(&self) -> Res<Catalog> {
        Ok(Catalog::open(&self.dirs.catalog())?)
    }

    /// The catalog, for a command that reads it: an error when no sync has made one.
    fn synced_catalog(&self) -> Res<Catalog> {
        if !self.dirs.catalog().exists() {
            return Err(not_found("there is no catalog yet")
                .hint("run `google-photos sync` first")
                .into());
        }
        self.catalog()
    }

    /// Text mode: per-item lines are streamed as they happen.
    fn text(&self) -> bool {
        self.mode == OutMode::Human
    }
}

/// A line on stdout, safe for a terminal (file names come from Google).
fn say(line: &str) {
    println!("{}", output::terminal_safe(line));
}

/// A line on stderr, safe for a terminal.
fn warn(line: &str) {
    eprintln!("{}", output::terminal_safe(line));
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// Unix milliseconds as RFC 3339, to the second.
fn stamp(ms: i64) -> String {
    rfc3339(ms.div_euclid(1000))
}

pub fn run() -> u8 {
    let cli: Cli = match output::parse() {
        Ok(c) => c,
        Err(code) => return code,
    };
    let mode = cli.out.mode();
    match command(cli, mode) {
        Ok(response) => response.print(mode),
        Err(fail) => classify(fail).report(mode),
    }
}

fn command(cli: Cli, mode: OutMode) -> Res<Response> {
    let (dirs, default_library) = match &cli.data_dir {
        Some(dir) => {
            let root = std::path::absolute(dir)?;
            (Dirs::under(&root), root.join("library"))
        }
        None => (Dirs::from_env(), pictures()),
    };
    let settings = Settings::load(&dirs, default_library)?;
    let library = match &cli.dir {
        Some(dir) => std::path::absolute(dir)?,
        None => settings.library_dir.clone(),
    };
    let ctx = Ctx {
        mode,
        dirs,
        settings,
        library,
    };
    match cli.command {
        Command::Status => status(&ctx),
        Command::Sync { full, no_download } => sync_cmd(&ctx, full, no_download),
        Command::List {
            since,
            until,
            kind,
            favorites,
            archived,
            trashed,
            text,
            limit,
        } => list(
            &ctx,
            Filter {
                since,
                until,
                kind: kind.map(|k| match k {
                    KindFilter::Photo => PHOTO,
                    KindFilter::Video => VIDEO,
                }),
                favorites,
                archived,
                trashed,
                text,
                limit,
            },
        ),
        Command::Info { id } => info(&ctx, &id),
        Command::Download { ids, all, trashed } => download(&ctx, ids, all, trashed),
        Command::Upload { files, no_sync } => upload(&ctx, &files, no_sync),
        Command::Trash { ids, yes } => trash(&ctx, &ids, yes),
        Command::Config { library_dir, download } => config(ctx, library_dir, download),
    }
}

// ---- status, sync, config ------------------------------------------------

fn status(ctx: &Ctx) -> Res<Response> {
    let (signed_in, sign_in_error) = match google_session::account() {
        Ok(_) => (Some(true), None),
        Err(google_session::Error::SignedOut) => (Some(false), None),
        Err(e) => (None, Some(e.to_string())),
    };
    let catalog = ctx.dirs.catalog();
    // Do not create a catalog just to report that there is none.
    let (counts, downloaded, last_sync, listed) = if catalog.exists() {
        let cat = ctx.catalog()?;
        let last = cat.meta(LAST_SYNC)?.and_then(|v| v.parse::<i64>().ok());
        (cat.counts()?, cat.downloaded()?, last, cat.meta(LISTED)?.is_some())
    } else {
        (Default::default(), 0, None, false)
    };
    let mode = ctx.settings.download.name();
    let v = json!({
        "signed_in": signed_in,
        "sign_in_error": sign_in_error,
        "catalog": catalog,
        "catalog_exists": catalog.exists(),
        "items": counts.items,
        "photos": counts.photos,
        "videos": counts.videos,
        "trashed": counts.trashed,
        "bytes": counts.bytes,
        "downloaded": downloaded,
        "last_sync": last_sync.map(rfc3339),
        "last_sync_unix": last_sync,
        "incremental_sync_ready": listed,
        "library_dir": ctx.library,
        "settings": ctx.dirs.settings(),
        "download_mode": mode,
    });
    let signed = match (signed_in, &sign_in_error) {
        (Some(true), _) => "yes".to_owned(),
        (Some(false), _) => "no (run `google-session sign-in`)".to_owned(),
        (None, e) => format!("unknown ({})", e.as_deref().unwrap_or("")),
    };
    let human = [
        format!("Signed in:     {signed}"),
        format!(
            "Catalog:       {}{}",
            catalog.display(),
            if catalog.exists() { "" } else { " (not created yet)" }
        ),
        format!(
            "Items:         {} ({} photos, {} videos; {downloaded} downloaded; {} in the trash)",
            counts.items, counts.photos, counts.videos, counts.trashed
        ),
        format!(
            "Last sync:     {}",
            last_sync.map_or_else(|| "never".to_owned(), rfc3339)
        ),
        format!("Library:       {}", ctx.library.display()),
        format!("Download mode: {mode}"),
    ]
    .join("\n");
    let state = match signed_in {
        Some(true) => "Signed in",
        Some(false) => "Not signed in",
        None => "Sign-in state unknown",
    };
    let summary = format!("{state}; {}", plural(counts.items as usize, "item", "items"));
    let response = Response::new(v, summary).human(human);
    Ok(if signed_in == Some(false) {
        response.exit(EXIT_ERROR)
    } else {
        response
    })
}

/// Syncs under the data directory's lock, so two syncs never interleave
/// their pages; with progress on stderr in text mode at a terminal.
fn run_sync(ctx: &Ctx, api: &Api, cat: &mut Catalog, full: bool) -> Res<Report> {
    let _lock = icloud_app::store::lock(&ctx.dirs.data, "lock")?;
    let tty = ctx.text() && std::io::stderr().is_terminal();
    let progress = move |r: &Report| {
        if tty {
            eprint!("\r\x1b[2Ksyncing: {} listed, {} removed", r.items, r.removed);
        }
    };
    let result = sync::run(api, cat, full, &progress);
    if tty {
        eprint!("\r\x1b[2K");
    }
    result.map_err(|e| match e.http_status() {
        // A token Google no longer honours is one way to get here.
        Some(400 | 404 | 410) => Fail::Cli(
            classify(e.into()).hint("if this keeps happening, list the library again: `google-photos sync --full`"),
        ),
        _ => e.into(),
    })
}

fn report_json(r: &Report) -> Value {
    json!({
        "mode": r.mode.name(),
        "items": r.items,
        "removed": r.removed,
        "pages": r.pages,
        "skipped": r.skipped,
    })
}

fn report_summary(r: &Report) -> String {
    let mode = match r.mode {
        sync::Mode::Full => "Full",
        sync::Mode::Incremental => "Incremental",
    };
    let mut summary = format!("{mode} sync: {} updated, {} removed", r.items, r.removed);
    if r.skipped > 0 {
        // Google changed something this does not read: say so, do not guess.
        summary.push_str(&format!(
            "; {} of the listing could not be read and were left out",
            plural(r.skipped, "entry", "entries")
        ));
    }
    summary
}

fn sync_cmd(ctx: &Ctx, full: bool, no_download: bool) -> Res<Response> {
    // Signed out, nothing can be listed: say so before making a catalog.
    google_session::account().map_err(Error::from)?;
    let api = Api::new();
    let mut cat = ctx.catalog()?;
    let report = run_sync(ctx, &api, &mut cat, full)?;
    let mut data = report_json(&report);
    let mut summary = report_summary(&report);
    let mut code = 0;
    if ctx.settings.download == DownloadMode::All && !no_download {
        let rows = rows_of(&cat, &cat.missing_originals(&ctx.library)?, true)?;
        let results = fetch_all(ctx, &api, &cat, &rows, false)?;
        let failed = results.iter().filter(|(_, r)| r.is_err()).count();
        let downloaded = results.len() - failed;
        data["downloaded"] = json!(downloaded);
        data["download_failed"] = json!(failed);
        summary.push_str(&format!("; {downloaded} downloaded"));
        if failed > 0 {
            summary.push_str(&format!(", {failed} failed"));
            code = EXIT_ERROR;
        }
    }
    Ok(Response::new(data, summary).exit(code))
}

fn config(mut ctx: Ctx, library_dir: Option<PathBuf>, download: Option<DownloadMode>) -> Res<Response> {
    let changed = library_dir.is_some() || download.is_some();
    if let Some(dir) = library_dir {
        ctx.settings.library_dir = std::path::absolute(dir)?;
    }
    if let Some(d) = download {
        ctx.settings.download = d;
    }
    if changed {
        ctx.settings.save(&ctx.dirs)?;
    }
    let mode = ctx.settings.download.name();
    let v = json!({
        "library_dir": ctx.settings.library_dir,
        "download": mode,
        "file": ctx.dirs.settings(),
        "saved": changed,
    });
    let summary = if changed {
        "Saved the preferences"
    } else {
        "The preferences"
    };
    let human = format!(
        "library_dir = {}\ndownload    = {mode}",
        ctx.settings.library_dir.display()
    );
    Ok(Response::new(v, summary).human(human))
}

// ---- reading the catalog ------------------------------------------------

fn row_json(r: &Row) -> Value {
    let i = &r.item;
    json!({
        "id": i.media_key,
        "filename": i.file_name,
        "created": stamp(i.taken),
        "created_unix": i.taken.div_euclid(1000),
        "kind": r.kind(),
        "size": i.size,
        "width": i.width,
        "height": i.height,
        "favorite": i.favorite,
        "archived": i.archived,
        "trashed": i.trashed != 0,
        "place": i.place,
        "local_path": r.existing(),
    })
}

fn list(ctx: &Ctx, filter: Filter) -> Res<Response> {
    let rows = ctx.synced_catalog()?.list(&filter)?;
    let human = rows
        .iter()
        .map(|r| {
            let local = r
                .existing()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "-".into());
            format!(
                "{}\t{}\t{}\t{}\t{}\t{}",
                r.item.media_key,
                stamp(r.item.taken),
                r.kind(),
                r.item.size,
                r.item.file_name,
                local
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let data: Vec<Value> = rows.iter().map(row_json).collect();
    Ok(Response::new(data, plural(rows.len(), "item", "items"))
        .human(human)
        .ids(rows.iter().map(|r| r.item.media_key.clone()).collect()))
}

fn row_or_fail(cat: &Catalog, id: &str) -> Res<Row> {
    cat.get(id)?.ok_or_else(|| {
        not_found(format!("no item {id} in the catalog"))
            .hint("ids come from `google-photos list` (run `google-photos sync` first)")
            .into()
    })
}

fn info(ctx: &Ctx, id: &str) -> Res<Response> {
    let row = row_or_fail(&ctx.synced_catalog()?, id)?;
    let i = &row.item;
    let mut v = row_json(&row);
    let more = json!({
        "sha1": i.sha1().map(|h| h.iter().map(|b| format!("{b:02x}")).collect::<String>()),
        "timezone_offset": i.tz_offset.map(|ms| ms.div_euclid(1000)),
        "uploaded": (i.uploaded > 0).then(|| stamp(i.uploaded)),
        "trashed_at": (i.trashed > 0).then(|| stamp(i.trashed)),
        "duration_ms": i.duration,
        "latitude": i.latitude,
        "longitude": i.longitude,
        "camera": {
            "make": i.make,
            "model": i.model,
            "aperture": i.aperture,
            "shutter_speed": i.shutter_speed,
            "iso": i.iso,
            "focal_length": i.focal_length,
        },
        "original_quality": i.original_quality,
        "edited": i.edited,
        "motion_photo": i.motion_photo,
        "origin": i.origin,
    });
    if let (Some(v), Value::Object(more)) = (v.as_object_mut(), more) {
        v.extend(more);
    }
    let mut lines = vec![
        format!("Id:        {}", i.media_key),
        format!("File name: {}", i.file_name),
        format!("Taken:     {}", stamp(i.taken)),
        format!("Kind:      {}", row.kind()),
        format!("Size:      {} bytes", i.size),
    ];
    if let (Some(w), Some(h)) = (i.width, i.height) {
        lines.push(format!("Pixels:    {w} x {h}"));
    }
    if let Some(place) = &i.place {
        lines.push(format!("Place:     {place}"));
    }
    if let Some(camera) = [i.make.as_deref(), i.model.as_deref()]
        .into_iter()
        .flatten()
        .reduce(|_, model| model)
    {
        lines.push(format!("Camera:    {camera}"));
    }
    if i.trashed != 0 {
        lines.push(format!("In trash:  since {}", stamp(i.trashed)));
    }
    lines.push(format!(
        "Saved at:  {}",
        row.existing()
            .map_or_else(|| "-".to_owned(), |p| p.display().to_string())
    ));
    Ok(Response::new(v, format!("{} ({})", i.file_name, row.kind()))
        .human(lines.join("\n"))
        .ids(vec![i.media_key.clone()]))
}

// ---- download -------------------------------------------------------------

/// The rows of `ids`, each once, in the order given. An id the catalog does
/// not have fails the command before anything is fetched, and so does one in
/// Google's trash unless `trashed` allows it.
fn rows_of(cat: &Catalog, ids: &[String], trashed: bool) -> Res<Vec<Row>> {
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();
    for id in ids.iter().filter(|id| seen.insert(id.as_str())) {
        let row = row_or_fail(cat, id)?;
        if row.item.trashed != 0 && !trashed {
            return Err(
                CliError::new("in_trash", EXIT_ERROR, format!("{id} is in Google's trash"))
                    .hint("pass --trashed to download it all the same")
                    .into(),
            );
        }
        rows.push(row);
    }
    Ok(rows)
}

/// Fetches each row's original, one after another. A sign-in that is gone
/// fails every item after it too, so it ends the command; any other failure
/// is that item's. With `lines`, text mode prints each as it finishes.
fn fetch_all(
    ctx: &Ctx,
    api: &Api,
    cat: &Catalog,
    rows: &[Row],
    lines: bool,
) -> Res<Vec<(String, Result<Fetched, Error>)>> {
    let mut library = Library::new(&ctx.library);
    let mut results = Vec::with_capacity(rows.len());
    for row in rows {
        let item = &row.item;
        let result = library.fetch(cat, row, |sink| api.download(&item.remote_url, is_video(item), sink));
        match &result {
            Err(e) if e.is_sign_in() => return Err(result.unwrap_err().into()),
            Ok(fetched) if lines && ctx.text() => say(&fetched.path.display().to_string()),
            Err(e) if ctx.text() => warn(&format!("error: {}: {e}", item.media_key)),
            _ => {}
        }
        results.push((item.media_key.clone(), result));
    }
    Ok(results)
}

fn download(ctx: &Ctx, ids: Vec<String>, all: bool, trashed: bool) -> Res<Response> {
    let cat = ctx.synced_catalog()?;
    let ids = if all { cat.missing_originals(&ctx.library)? } else { ids };
    let rows = rows_of(&cat, &ids, trashed)?;
    if rows.is_empty() {
        return Ok(Response::new(json!([]), "Nothing to download").ids(Vec::new()));
    }
    let results = fetch_all(ctx, &Api::new(), &cat, &rows, true)?;
    let failed = results.iter().filter(|(_, r)| r.is_err()).count();
    let code = if failed > 0 { EXIT_ERROR } else { 0 };
    if ctx.text() {
        // Every line is already out.
        return Ok(Response::silent().exit(code));
    }
    let entry = |id: &str| match results.iter().find(|(i, _)| i == id) {
        Some((_, Ok(f))) => json!({ "id": id, "path": f.path, "downloaded": f.downloaded }),
        Some((_, Err(e))) => json!({ "id": id, "error": e.to_string(), "code": code_of(e) }),
        None => json!({ "id": id, "error": "not tried", "code": "error" }),
    };
    let data: Vec<Value> = ids.iter().map(|id| entry(id)).collect();
    let ok: Vec<String> = results
        .iter()
        .filter(|(_, r)| r.is_ok())
        .map(|(id, _)| id.clone())
        .collect();
    let fetched = results
        .iter()
        .filter(|(_, r)| r.as_ref().is_ok_and(|f| f.downloaded))
        .count();
    let here = ok.len() - fetched;
    let mut summary = format!("Downloaded {}", plural(fetched, "item", "items"));
    if here > 0 {
        summary.push_str(&format!("; {here} already in the folder"));
    }
    if failed > 0 {
        summary.push_str(&format!("; {failed} failed"));
    }
    Ok(Response::new(data, summary).ids(ok).exit(code))
}

// ---- upload and trash -----------------------------------------------------

fn upload(ctx: &Ctx, files: &[PathBuf], no_sync: bool) -> Res<Response> {
    let api = Api::new();
    let mut entries = Vec::with_capacity(files.len());
    let (mut uploaded, mut duplicates, mut failed) = (0, 0, 0);
    let mut ids = Vec::new();
    for file in files {
        if ctx.text() && std::io::stderr().is_terminal() {
            warn(&format!("uploading {}", file.display()));
        }
        match write::upload(&api, file) {
            Err(e) if e.is_sign_in() => return Err(e.into()),
            Ok(done) => {
                if done.duplicate {
                    duplicates += 1;
                } else {
                    uploaded += 1;
                }
                if ctx.text() {
                    let note = if done.duplicate { " (already at Google)" } else { "" };
                    say(&format!("{}\t{}{note}", done.media_key, file.display()));
                }
                ids.push(done.media_key.clone());
                entries.push(json!({ "file": file, "id": done.media_key, "duplicate": done.duplicate }));
            }
            Err(e) => {
                failed += 1;
                if ctx.text() {
                    warn(&format!("error: {}: {e}", file.display()));
                }
                entries.push(json!({ "file": file, "error": e.to_string(), "code": code_of(&e) }));
            }
        }
    }
    // The new items reach the catalog the way everything does: by a sync.
    let (sync, sync_error) = if no_sync || uploaded == 0 {
        (None, None)
    } else {
        match ctx.catalog().and_then(|mut cat| run_sync(ctx, &api, &mut cat, false)) {
            Ok(report) => (Some(report_json(&report)), None),
            Err(fail) => (None, Some(classify(fail).message)),
        }
    };
    let code = if failed > 0 || sync_error.is_some() {
        EXIT_ERROR
    } else {
        0
    };
    if let Some(e) = &sync_error
        && ctx.text()
    {
        warn(&format!("error: the sync after the upload failed: {e}"));
    }
    if ctx.text() {
        return Ok(Response::silent().exit(code));
    }
    let mut summary = format!("Uploaded {}", plural(uploaded, "file", "files"));
    if duplicates > 0 {
        summary.push_str(&format!("; {duplicates} already at Google"));
    }
    if failed > 0 {
        summary.push_str(&format!("; {failed} failed"));
    }
    let data = json!({
        "files": entries,
        "uploaded": uploaded,
        "duplicates": duplicates,
        "failed": failed,
        "sync": sync,
        "sync_error": sync_error,
    });
    Ok(Response::new(data, summary).ids(ids).exit(code))
}

fn trash(ctx: &Ctx, ids: &[String], yes: bool) -> Res<Response> {
    let mut cat = ctx.synced_catalog()?;
    let rows = rows_of(&cat, ids, true)?;
    let (already, live): (Vec<&Row>, Vec<&Row>) = rows.iter().partition(|r| r.item.trashed != 0);
    for row in &live {
        if row.item.sha1().is_none() {
            return Err(Fail::Cli(icloud_app::cli::other(format!(
                "Google lists no checksum for {}, and the trash call names an item by it",
                row.item.media_key
            ))));
        }
    }
    if !live.is_empty() {
        let question = format!(
            "Move {} to the trash in Google Photos, on every device?",
            plural(live.len(), "item", "items")
        );
        icloud_app::cli::confirm(ctx.mode, "trash", yes, &question)?;
    }
    let api = Api::new();
    let keys: Vec<&str> = live.iter().map(|r| r.item.dedup_key.as_str()).collect();
    // One call for them all: it succeeds or fails as a whole.
    let outcome = if keys.is_empty() {
        Ok(())
    } else {
        write::trash(&api, &keys)
    };
    let error = match outcome {
        Err(e) if e.is_sign_in() => return Err(e.into()),
        Err(e) => Some(e),
        Ok(()) => None,
    };
    // The catalog learns of it from Google, like any change made elsewhere.
    let sync_error = if error.is_none() && !live.is_empty() {
        run_sync(ctx, &api, &mut cat, false)
            .err()
            .map(|fail| classify(fail).message)
    } else {
        None
    };
    let mut done = Vec::new();
    let data: Vec<Value> = rows
        .iter()
        .map(|row| {
            let id = &row.item.media_key;
            match (&error, row.item.trashed != 0) {
                (Some(e), false) => json!({ "id": id, "error": e.to_string(), "code": code_of(e) }),
                (_, was) => {
                    done.push(id.clone());
                    json!({ "id": id, "trashed": true, "already": was })
                }
            }
        })
        .collect();
    let code = if error.is_some() || sync_error.is_some() {
        EXIT_ERROR
    } else {
        0
    };
    let summary = match &error {
        Some(e) => format!("Nothing was moved to the trash: {e}"),
        None => format!(
            "Moved {} to Google's trash{}",
            plural(live.len(), "item", "items"),
            if already.is_empty() {
                String::new()
            } else {
                format!("; {} already there", already.len())
            }
        ),
    };
    if let Some(e) = &sync_error {
        warn(&format!("warning: the sync after it failed: {e}"));
    }
    let human = if error.is_some() {
        String::new()
    } else {
        summary.clone()
    };
    if let Some(e) = &error
        && ctx.text()
    {
        warn(&format!("error: {e}"));
        return Ok(Response::silent().exit(code));
    }
    Ok(Response::new(data, summary).human(human).ids(done).exit(code))
}

// ---- dates ----------------------------------------------------------------

/// `YYYY-MM-DD`, `YYYY-MM-DDTHH:MM[:SS][Z]` (UTC), or Unix seconds.
fn parse_date(s: &str) -> std::result::Result<i64, String> {
    let bad = || format!("{s:?} is not YYYY-MM-DD, YYYY-MM-DDTHH:MM:SS or Unix seconds");
    if let Ok(n) = s.parse::<i64>() {
        return Ok(n);
    }
    let (date, time) = s.split_once(['T', ' ']).unwrap_or((s, ""));
    let num = |p: &str| p.parse::<i64>().map_err(|_| bad());
    let parts: Vec<&str> = date.split('-').collect();
    let [y, m, d] = parts.as_slice() else { return Err(bad()) };
    let (y, m, d) = (num(y)?, num(m)?, num(d)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(bad());
    }
    let mut secs = 0;
    let time = time.trim_end_matches('Z');
    if !time.is_empty() {
        let t: Vec<&str> = time.split(':').collect();
        if !(2..=3).contains(&t.len()) {
            return Err(bad());
        }
        let (h, mi, se) = (num(t[0])?, num(t[1])?, t.get(2).map_or(Ok(0), |x| num(x))?);
        if h > 23 || mi > 59 || se > 60 {
            return Err(bad());
        }
        secs = h * 3600 + mi * 60 + se;
    }
    Ok(days_from_civil(y, m as u32, d as u32) * 86_400 + secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cli_definition_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn dates_are_utc() {
        assert_eq!(parse_date("1970-01-01"), Ok(0));
        assert_eq!(parse_date("2023-11-14T22:13:20Z"), Ok(1_700_000_000));
        assert_eq!(parse_date("2023-11-14 22:13"), Ok(1_699_999_980));
        assert_eq!(parse_date("1700000000"), Ok(1_700_000_000));
        for bad in ["yesterday", "2023-13-01", "2023-11-14T25:00", "2023-11"] {
            assert!(parse_date(bad).is_err(), "{bad}");
        }
        assert_eq!(stamp(1_700_000_000_999), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn failures_carry_their_stable_code() {
        let code = |e: Error| classify(e.into()).code;
        assert_eq!(code(google_session::Error::SignedOut.into()), "sign_in_required");
        assert_eq!(
            code(google_session::Error::Rejected("x".into()).into()),
            "session_rejected"
        );
        assert_eq!(code(google_session::Error::Network("x".into()).into()), "offline");
        assert_eq!(code(Error::Checksum("x".into())), "checksum_mismatch");
        assert_eq!(code(Error::Other("x".into())), "error");
        assert_eq!(code(std::io::Error::other("x").into()), "io");
        let trouble = classify(
            Error::from(google_session::Error::Http {
                status: 503,
                message: String::new(),
            })
            .into(),
        );
        assert_eq!((trouble.code.as_str(), trouble.hint.is_some()), ("http", true));
        assert!(Error::from(google_session::Error::SignedOut).is_sign_in());
    }
}
