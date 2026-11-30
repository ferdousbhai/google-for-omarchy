//! One sync: read Keep, read the folder, ask [`crate::plan`] what to do,
//! and do it.
//!
//! The order of a round is what keeps a failure from costing text. Changes
//! are sent to Keep first, in one call, and the answer is checked: a note is
//! only recorded as in step once Keep's own copy reads as what was sent
//! ([`Engine::apply`]). Files are written after that, each one only if it
//! still holds what the plan read (an edit made during the sync waits for
//! the next one), through a temporary file and a rename. The state is saved
//! after the fetch, before a new note is sent (with the ID it will have, so
//! a lost answer cannot make it twice) and at the end. A run killed between
//! a file's write and the save finds the file and Keep saying the same
//! thing, which is in step.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use icloud_app::store;
use icloud_session::time::{now_ms, rfc3339};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::Client;
use crate::markdown;
use crate::node::{self, Edit, Ids, Nodes};
use crate::plan::{self, ARCHIVE, Action, Base, Local, Plan, Remote, Step, Then, Waiting};

const STATE_FILE: &str = "state.json";
const STATE_VERSION: u32 = 1;
/// A file larger than this is not a note: Keep's own limit is far lower.
const MAX_FILE: u64 = 1024 * 1024;
/// A conflicted copy made by one round is sent by the next; a third round
/// would mean the rounds are not settling.
const MAX_ROUNDS: usize = 3;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Session(#[from] google_session::Error),
    #[error("{0}")]
    Io(#[from] io::Error),
    /// The folder is gone while notes were in step with it: a disk not
    /// mounted reads like this, and must not read as every file removed.
    #[error("{} is missing", .0.display())]
    FolderMissing(PathBuf),
    #[error("this sync would move {deletions} of {total} notes to Keep's trash")]
    TooManyDeletions { deletions: usize, total: usize },
    #[error("{} was synced with another Google account", .folder.display())]
    OtherAccount { folder: PathBuf },
    #[error("the sync state belongs to {}, not {}", .bound.display(), .folder.display())]
    OtherFolder { folder: PathBuf, bound: PathBuf },
}

pub type Result<T> = std::result::Result<T, Error>;

/// What `status` says of the last sync that failed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Problem {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
}

/// What this computer knows between syncs. The notes' text is in it (the
/// nodes as Keep sent them, and each file's content when it was last in
/// step), so it sits beside the folder's own privacy, not above it.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    /// The account and folder this state is of. Another of either would
    /// read as every note or every file having been removed.
    pub account: Option<String>,
    pub folder: Option<String>,
    /// Keep's `toVersion` of the last answer taken in.
    pub keep_version: Option<String>,
    pub nodes: Nodes,
    /// Note ID to its file when the two last agreed.
    pub files: BTreeMap<String, Base>,
    pub last_sync_ms: Option<i64>,
    pub problem: Option<Problem>,
}

impl State {
    pub fn load(dir: &Path) -> io::Result<State> {
        Ok(
            store::read_json_version(&dir.join(STATE_FILE), STATE_VERSION)?.unwrap_or(State {
                version: STATE_VERSION,
                ..State::default()
            }),
        )
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        store::write_json(&dir.join(STATE_FILE), self)
    }
}

/// One thing a sync did (or, in a dry run, would do).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// `download`, `move`, `remove`, `conflict`, `upload`, `create`, `trash`.
    pub action: &'static str,
    pub path: String,
    /// Where a `move` or `conflict` put the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

/// Something in the folder that is not a note's file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NotSynced {
    pub path: String,
    pub reason: &'static str,
}

/// A change that failed and will be tried again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failed {
    pub path: String,
    pub message: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Outcome {
    pub folder: PathBuf,
    pub dry_run: bool,
    pub download_only: bool,
    /// Notes in step with a file after this sync.
    pub notes: usize,
    pub changes: Vec<Change>,
    pub pending: Vec<Waiting>,
    pub held: Vec<Waiting>,
    pub problems: Vec<Failed>,
    pub not_synced: Vec<NotSynced>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub dry_run: bool,
    pub download_only: bool,
    /// `--yes`.
    pub yes: bool,
    /// The background sync leaves alone a file changed more recently than
    /// this: an editor or another sync tool may still be writing it.
    pub settle: Option<Duration>,
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// `~/Documents/Keep`, beside `~/Documents/Reminders`.
pub fn default_folder() -> PathBuf {
    home().join("Documents/Keep")
}

/// `$XDG_DATA_HOME/google-keep`.
pub fn default_state_dir() -> PathBuf {
    store::data_dir("google-keep").unwrap_or_else(|| home().join(".local/share/google-keep"))
}

fn hostname() -> String {
    fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty() && !s.contains('/'))
        .unwrap_or_else(|| "this computer".to_string())
}

/// While Keep has the folder, Omacloud leaves it alone: each sync puts an
/// empty `.nosync` file in it (`icloud_app::leave`), new folder or old. The
/// notes are in Google's cloud already. A hidden name, so never a note.
fn hold(folder: &Path) {
    if let Err(e) = icloud_app::leave::hold(folder) {
        icloud_app::cli::warning(&format!("could not mark {} as Google Keep's: {e}", folder.display()));
    }
}

/// The folder's Markdown files, the paths that exist but could not be read,
/// and what else is there.
pub struct Scan {
    pub local: Vec<Local>,
    pub blocked: BTreeSet<String>,
    pub not_synced: Vec<NotSynced>,
}

pub fn scan(folder: &Path, settle: Option<Duration>) -> io::Result<Scan> {
    let mut out = Scan {
        local: Vec::new(),
        blocked: BTreeSet::new(),
        not_synced: Vec::new(),
    };
    let now = SystemTime::now();
    for sub in ["", ARCHIVE] {
        let dir = if sub.is_empty() {
            folder.to_path_buf()
        } else {
            folder.join(sub)
        };
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound && !sub.is_empty() => continue,
            // `Archive` that is a file, not a folder.
            Err(e) if e.kind() == io::ErrorKind::NotADirectory && !sub.is_empty() => continue,
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                out.not_synced.push(NotSynced {
                    path: entry.file_name().to_string_lossy().into_owned(),
                    reason: "its name is not UTF-8",
                });
                continue;
            };
            // Hidden names are other tools' (Syncthing's folder marker,
            // an editor's swap file) and this one's temporary files.
            if name.starts_with('.') {
                continue;
            }
            let path = if sub.is_empty() {
                name.clone()
            } else {
                format!("{sub}/{name}")
            };
            let meta = fs::symlink_metadata(entry.path())?;
            let mut skip = |reason: &'static str| {
                out.not_synced.push(NotSynced {
                    path: path.clone(),
                    reason,
                });
            };
            if meta.is_dir() {
                if !(sub.is_empty() && name == ARCHIVE) {
                    skip("a folder: only the notes folder and Archive hold notes");
                }
            } else if !name.ends_with(".md") {
                skip("not a .md file");
            } else if name.contains(".sync-conflict-") {
                skip("a Syncthing conflict copy: merge it into its file by hand, then remove it");
            } else if !meta.is_file() {
                skip("a link, not a file");
                out.blocked.insert(path);
            } else if meta.len() > MAX_FILE {
                skip("larger than a note can be");
                out.blocked.insert(path);
            } else {
                match fs::read_to_string(entry.path()) {
                    Ok(text) => out.local.push(Local {
                        path,
                        text,
                        fresh: settle.is_some_and(|settle| {
                            meta.modified()
                                .ok()
                                .and_then(|m| now.duration_since(m).ok())
                                .is_some_and(|age| age < settle)
                        }),
                    }),
                    // Removed between the listing and the read.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                        skip("not UTF-8 text");
                        out.blocked.insert(path);
                    }
                    Err(_) => {
                        skip("it could not be read");
                        out.blocked.insert(path);
                    }
                }
            }
        }
    }
    out.local.sort_by(|a, b| a.path.cmp(&b.path));
    out.not_synced.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// Replaces `path` with `text`: a hidden file beside it, synced, renamed.
fn write_file(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    let dir = path.parent().expect("a file in the folder");
    fs::create_dir_all(dir)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.keep-tmp-{}", std::process::id()));
    let written = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Renames a file to a name nothing has. `rename(2)` alone would replace
/// what is there; the check and the rename are not one step, but nothing
/// else here writes into the folder while the lock is held.
fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    if fs::symlink_metadata(to).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} is in the way", to.display()),
        ));
    }
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::rename(from, to)
}

fn change(action: &'static str, path: &str, to: Option<&str>) -> Change {
    Change {
        action,
        path: path.to_string(),
        to: to.map(str::to_string),
    }
}

/// An action as the outcome lists it.
fn describe(action: &Action) -> Change {
    match action {
        Action::Write { path, .. } => change("download", path, None),
        Action::Move { from, to } => change("move", from, Some(to)),
        Action::Remove { path, .. } => change("remove", path, None),
        Action::SetAside { from, to } => change("conflict", from, Some(to)),
        Action::Upload { path, .. } => change("upload", path, None),
        Action::Create { path, .. } => change("create", path, None),
        Action::Trash { path, .. } => change("trash", path, None),
    }
}

pub struct Engine<'a> {
    pub client: &'a Client,
    pub folder: PathBuf,
    pub state_dir: PathBuf,
    pub options: Options,
}

impl Engine<'_> {
    /// Refuses a state that is another account's or another folder's, and
    /// claims a new one for both.
    fn bind(&self, state: &mut State, email: &str) -> Result<()> {
        let here = std::path::absolute(&self.folder)?;
        match &state.folder {
            Some(bound) if Path::new(bound) != here => {
                return Err(Error::OtherFolder {
                    folder: here,
                    bound: PathBuf::from(bound),
                });
            }
            Some(_) => {}
            None => state.folder = Some(here.to_string_lossy().into_owned()),
        }
        match &state.account {
            Some(bound) if !bound.eq_ignore_ascii_case(email) => return Err(Error::OtherAccount { folder: here }),
            Some(_) => {}
            None => state.account = Some(email.to_string()),
        }
        Ok(())
    }

    /// Takes in everything Keep changed since the state's version. Keep may
    /// ask for a fresh start: the nodes are then read again from nothing,
    /// and the files' bases still say which file is which note.
    fn fetch(&self, state: &mut State) -> Result<()> {
        let mut changes = self.client.changes(state.keep_version.as_deref(), &[])?;
        if changes.full_resync {
            state.nodes.clear();
            state.keep_version = None;
            changes = self.client.changes(None, &[])?;
            if changes.full_resync {
                return Err(google_session::Error::BadResponse(
                    "Keep asked for a full resync twice in a row".to_string(),
                )
                .into());
            }
        }
        node::apply(&mut state.nodes, changes.nodes);
        state.keep_version = Some(changes.version);
        Ok(())
    }

    pub fn sync(&self) -> Result<Outcome> {
        // First, so that being signed out is what a signed-out sync says.
        let account = google_session::account()?;
        let mut state = State::load(&self.state_dir)?;
        self.bind(&mut state, &account.email)?;
        if !self.folder.is_dir() {
            if !state.files.is_empty() {
                return Err(Error::FolderMissing(self.folder.clone()));
            }
            if !self.options.dry_run {
                fs::create_dir_all(&self.folder)?;
            }
        }
        if !self.options.dry_run {
            hold(&self.folder);
        }
        self.fetch(&mut state)?;
        if !self.options.dry_run {
            state.save(&self.state_dir)?;
        }

        let mut outcome = Outcome {
            folder: self.folder.clone(),
            dry_run: self.options.dry_run,
            download_only: self.options.download_only,
            ..Outcome::default()
        };
        let opts = plan::Options {
            download_only: self.options.download_only,
            yes: self.options.yes,
            host: hostname(),
            date: rfc3339(now_ms() / 1000)[..10].to_string(),
        };
        let mut ids = Ids::new();
        for round in 1..=MAX_ROUNDS {
            let scan = if self.folder.is_dir() {
                scan(&self.folder, self.options.settle)?
            } else {
                // A dry run before the folder exists.
                Scan {
                    local: Vec::new(),
                    blocked: BTreeSet::new(),
                    not_synced: Vec::new(),
                }
            };
            let remote: Vec<Remote> = node::notes(&state.nodes)
                .into_iter()
                .map(|n| Remote {
                    id: n.id,
                    title: n.title,
                    archived: n.archived,
                    trashed: n.trashed,
                    content: n.content,
                })
                .collect();
            let plan = plan::plan(&state.files, &remote, &scan.local, &scan.blocked, &opts);
            outcome.pending.clone_from(&plan.pending);
            outcome.held.clone_from(&plan.held);
            outcome.not_synced = scan.not_synced;
            outcome.warnings.extend(plan.warnings.iter().cloned());
            if self.options.dry_run {
                if let Some((deletions, total)) = plan.too_many {
                    outcome.warnings.push(format!(
                        "this sync would move {deletions} of {total} notes to Keep's trash, which needs `sync --yes`"
                    ));
                }
                outcome
                    .changes
                    .extend(plan.steps.iter().flat_map(|s| &s.actions).map(describe));
                break;
            }
            if let Some((deletions, total)) = plan.too_many {
                return Err(Error::TooManyDeletions { deletions, total });
            }
            let before = outcome.changes.len();
            self.apply(&plan, &mut state, &mut ids, &mut outcome)?;
            if !plan.again || outcome.changes.len() == before || round == MAX_ROUNDS {
                break;
            }
        }
        outcome.notes = state.files.values().filter(|b| !b.pending).count();
        if !self.options.dry_run {
            state.last_sync_ms = Some(now_ms());
            state.save(&self.state_dir)?;
        }
        Ok(outcome)
    }

    /// Does one round's plan: everything for Keep in one call, then each
    /// note's file changes, then its new base.
    fn apply(&self, plan: &Plan, state: &mut State, ids: &mut Ids, outcome: &mut Outcome) -> Result<()> {
        let now = now_ms();
        let mut send: Vec<Value> = Vec::new();
        let mut skipped: BTreeSet<usize> = BTreeSet::new();
        let mut made: BTreeMap<usize, String> = BTreeMap::new();
        for (n, step) in plan.steps.iter().enumerate() {
            for action in &step.actions {
                match action {
                    Action::Upload {
                        id,
                        path,
                        title,
                        archived,
                        content,
                    } => {
                        let edit = Edit {
                            title: title.clone(),
                            archived: *archived,
                            content: content.clone(),
                        };
                        match node::edit(&state.nodes, id, &edit, ids, now) {
                            Ok(nodes) => send.extend(nodes),
                            Err(reason) => {
                                outcome.held.push(Waiting {
                                    action: "upload",
                                    path: path.clone(),
                                    reason,
                                });
                                skipped.insert(n);
                            }
                        }
                    }
                    Action::Create {
                        id,
                        title,
                        archived,
                        content,
                        ..
                    } => {
                        let id = id.clone().unwrap_or_else(|| ids.node(now));
                        // Recorded before it is sent: Keep having this ID
                        // later means the note was made, whatever became
                        // of the answer.
                        if let Then::Keep(base) = &step.then {
                            state.files.insert(
                                id.clone(),
                                Base {
                                    pending: true,
                                    ..base.clone()
                                },
                            );
                        }
                        send.extend(node::create(ids, now, &id, title, *archived, content));
                        made.insert(n, id);
                    }
                    Action::Trash { id, .. } => send.extend(node::trash(&state.nodes, id, now)),
                    _ => {}
                }
            }
        }
        if !send.is_empty() {
            state.save(&self.state_dir)?;
            let changes = self.client.changes(state.keep_version.as_deref(), &send)?;
            if changes.full_resync {
                // What was sent may or may not have been taken; the next
                // sync reads everything again and finds out.
                state.nodes.clear();
                state.keep_version = None;
                state.save(&self.state_dir)?;
                return Err(google_session::Error::BadResponse(
                    "Keep asked for a full resync while changes were being sent; sync again".to_string(),
                )
                .into());
            }
            for node in changes.nodes.iter().filter(|n| n.get("mergeConflict").is_some()) {
                outcome.warnings.push(format!(
                    "Keep reported a merge conflict on a node of type {}; open the note in Keep to check it",
                    node["type"].as_str().unwrap_or("unknown")
                ));
            }
            node::apply(&mut state.nodes, changes.nodes);
            state.keep_version = Some(changes.version);
            state.save(&self.state_dir)?;
        }

        for (n, step) in plan.steps.iter().enumerate() {
            if skipped.contains(&n) {
                continue;
            }
            let id = step.id.clone().or_else(|| made.get(&n).cloned());
            if self.apply_step(step, id.as_deref(), state, outcome) {
                match (&step.then, id) {
                    (Then::Keep(base), Some(id)) => {
                        state.files.insert(id, base.clone());
                    }
                    (Then::Forget, Some(id)) => {
                        state.files.remove(&id);
                    }
                    (_, None) => {}
                }
            }
        }
        state.save(&self.state_dir)?;
        Ok(())
    }

    /// One note's actions, in order; `false` as soon as one could not be
    /// done, which leaves the note's base as it was for the next sync.
    fn apply_step(&self, step: &Step, id: Option<&str>, state: &State, outcome: &mut Outcome) -> bool {
        let taken = |outcome: &mut Outcome, path: &str, what: &str| {
            outcome.problems.push(Failed {
                path: path.to_string(),
                message: format!("Keep did not take {what}; it will be sent again"),
            });
            false
        };
        let failed = |outcome: &mut Outcome, path: &str, e: io::Error| {
            outcome.problems.push(Failed {
                path: path.to_string(),
                message: e.to_string(),
            });
            false
        };
        let changed = |outcome: &mut Outcome, path: &str| {
            outcome.pending.push(Waiting {
                action: "download",
                path: path.to_string(),
                reason: "the file changed during the sync".to_string(),
            });
            false
        };
        for action in &step.actions {
            // What Keep answered is the test of what was sent: a note is in
            // step only when Keep's copy reads as the file does.
            let done = match action {
                Action::Upload {
                    id,
                    path,
                    title,
                    archived,
                    content,
                } => match node::note(&state.nodes, id) {
                    Some(note)
                        if content.as_ref().is_none_or(|c| *c == note.content)
                            && title.as_ref().is_none_or(|t| *t == note.title)
                            && archived.is_none_or(|a| a == note.archived) =>
                    {
                        true
                    }
                    _ => taken(outcome, path, "the edit"),
                },
                Action::Create { path, content, .. } => match id.and_then(|id| node::note(&state.nodes, id)) {
                    Some(note) if note.content == *content && !note.trashed => true,
                    _ => taken(outcome, path, "the new note"),
                },
                Action::Trash { id, path } => match node::note(&state.nodes, id) {
                    Some(note) if !note.trashed => taken(outcome, path, "the removal"),
                    _ => true,
                },
                Action::Write { path, content, expect } => {
                    let file = self.folder.join(path);
                    let now = match fs::read_to_string(&file) {
                        Ok(text) => Some(text),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                        Err(e) => return failed(outcome, path, e),
                    };
                    if now != *expect {
                        return changed(outcome, path);
                    }
                    match write_file(&file, &markdown::render(content)) {
                        Ok(()) => true,
                        Err(e) => failed(outcome, path, e),
                    }
                }
                Action::Move { from, to } | Action::SetAside { from, to } => {
                    match move_file(&self.folder.join(from), &self.folder.join(to)) {
                        Ok(()) => true,
                        Err(e) => failed(outcome, from, e),
                    }
                }
                Action::Remove { path, expect } => {
                    let file = self.folder.join(path);
                    match fs::read_to_string(&file) {
                        Ok(text) if text == *expect => match fs::remove_file(&file) {
                            Ok(()) => true,
                            Err(e) => failed(outcome, path, e),
                        },
                        Ok(_) => changed(outcome, path),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
                        Err(e) => failed(outcome, path, e),
                    }
                }
            };
            if !done {
                return false;
            }
            outcome.changes.push(describe(action));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scan_takes_markdown_files_and_names_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("Archive/Deeper")).unwrap();
        fs::create_dir_all(root.join("Projects")).unwrap();
        fs::write(root.join("Plan.md"), "hello\n").unwrap();
        fs::write(root.join("Archive/Old.md"), "old\n").unwrap();
        fs::write(root.join(".hidden.md"), "x").unwrap();
        fs::write(root.join(".nosync"), "").unwrap();
        fs::write(root.join("photo.jpg"), [0xff, 0xd8]).unwrap();
        fs::write(root.join("Binary.md"), [0xff, 0xfe, 0x00]).unwrap();
        fs::write(root.join("Plan.sync-conflict-20261114-093000-ABCDEFG.md"), "copy").unwrap();
        std::os::unix::fs::symlink(root.join("Plan.md"), root.join("Link.md")).unwrap();

        let scan = scan(root, None).unwrap();
        let paths: Vec<&str> = scan.local.iter().map(|l| l.path.as_str()).collect();
        assert_eq!(paths, ["Archive/Old.md", "Plan.md"]);
        assert!(scan.local.iter().all(|l| !l.fresh));
        assert_eq!(
            scan.blocked,
            BTreeSet::from(["Binary.md".to_string(), "Link.md".to_string()])
        );
        let named: Vec<&str> = scan.not_synced.iter().map(|n| n.path.as_str()).collect();
        assert_eq!(
            named,
            [
                "Archive/Deeper",
                "Binary.md",
                "Link.md",
                "Plan.sync-conflict-20261114-093000-ABCDEFG.md",
                "Projects",
                "photo.jpg"
            ]
        );

        // The background sync leaves a file just written for the next pass.
        let scan = super::scan(root, Some(Duration::from_secs(3600))).unwrap();
        assert!(scan.local.iter().all(|l| l.fresh));
    }

    #[test]
    fn a_file_is_replaced_whole_and_a_move_replaces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Archive/Note.md");
        write_file(&file, "one\n").unwrap();
        write_file(&file, "two\n").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "two\n");
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);

        let other = dir.path().join("Other.md");
        fs::write(&other, "other").unwrap();
        assert!(move_file(&file, &other).is_err());
        assert_eq!(fs::read_to_string(&other).unwrap(), "other");
        move_file(&file, &dir.path().join("Moved.md")).unwrap();
        assert!(!file.exists());
    }
}
