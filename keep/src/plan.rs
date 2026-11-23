//! The decisions: given what was in step last time (`base`), the notes Keep
//! has now and the files the folder has now, what brings the two back in
//! step. Pure: nothing here touches a file or the network, so every rule
//! has a test.
//!
//! A file carries no ID. What ties a file to its note is the base: the
//! note's path, title and content when the two last agreed. The rules:
//!
//! - A side that changed while the other did not wins. An edited file is
//!   sent to Keep; a note edited in Keep is written to its file.
//! - Both changed: both are kept. The file is set aside as
//!   `name (conflicted copy <host> <date>).md` and Keep's version takes the
//!   name; the copy is a new file, so it becomes a note of its own in the
//!   next round. Two sides that changed to the same thing are in step.
//! - A new `.md` file is a new note, titled after the file; one in
//!   `Archive/` is archived. A new file that is most of a note whose file is
//!   gone ([`renames`]) is that file renamed or moved: the note is retitled
//!   or (un)archived, and keeps everything else. A file as like two notes as
//!   either, or two files as like one note, changes nothing until one is
//!   put back.
//! - A removed file trashes its note, but an edit beats a delete: a note
//!   that changed in Keep meanwhile is written back instead. A note trashed
//!   in Keep takes its file with it when the file is as it was last synced
//!   (the text is in Keep's trash); an edited one stays and becomes a new
//!   note.
//! - A note retitled or (un)archived in Keep moves its file. When both
//!   sides renamed, Keep's title wins: a title is a name, and no text is
//!   lost.
//!
//! What keeps a bad folder from costing notes:
//!
//! - Removals that are most of the folder (more than three and more than
//!   half the notes, or every note of two or more) are not believed:
//!   [`Plan::too_many`] is set and the caller refuses the sync without
//!   `--yes`.
//! - An emptied or cut-off file ([`markdown::suspicious`]) is not sent: it
//!   is held, named with the reason, until `sync --yes` or until the file
//!   is put right.
//! - A file that exists but could not be read is `blocked`: its note is
//!   left alone, since "not read" must never be taken for "gone". A file
//!   still being written (`fresh`, the background sync only) waits, and
//!   while any new file waits no note is trashed: the new file may be a
//!   removed one under its new name.
//!
//! With [`Options::download_only`] nothing is planned for Keep: what would
//! be sent is listed in [`Plan::pending`], and the base is left as it was so
//! a later sync still sees it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::markdown::{self, Content};

/// The folder archived notes are in.
pub const ARCHIVE: &str = "Archive";
/// A file name's longest stem, in characters: well under what a file
/// system takes, with room for a conflicted copy's suffix.
const STEM_MAX: usize = 100;
/// An untitled note is named after this much of its first line.
const FIRST_LINE_MAX: usize = 60;

/// A note and its file when they last agreed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Base {
    /// Under the folder: `Name.md` or `Archive/Name.md`.
    pub path: String,
    pub title: String,
    pub archived: bool,
    pub content: Content,
    /// A note made from a file and sent, not yet seen in Keep: when Keep
    /// turns out not to have it, it is sent again under the same ID.
    #[serde(default)]
    pub pending: bool,
}

/// A note in Keep now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub id: String,
    pub title: String,
    pub archived: bool,
    pub trashed: bool,
    pub content: Content,
}

/// A Markdown file in the folder now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Local {
    pub path: String,
    pub text: String,
    /// Changed so recently that it may still be being written.
    pub fresh: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub download_only: bool,
    /// `--yes`: believe many removals at once, and emptied files.
    pub yes: bool,
    /// For a conflicted copy's name.
    pub host: String,
    pub date: String,
}

/// One thing to do. The local ones say what the file must still hold when
/// they are done (`expect`), so an edit made during the sync is not lost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Write Keep's version to `path`. `expect` is the file's text now;
    /// `None` when there is no file there.
    Write {
        path: String,
        content: Content,
        expect: Option<String>,
    },
    /// Rename the file: the note was retitled or (un)archived in Keep.
    Move { from: String, to: String },
    /// Remove the file of a note trashed in Keep.
    Remove { path: String, expect: String },
    /// Rename the file to a conflicted copy, freeing its name.
    SetAside { from: String, to: String },
    /// Send the file's changes to the note.
    Upload {
        id: String,
        path: String,
        title: Option<String>,
        archived: Option<bool>,
        content: Option<Content>,
    },
    /// Make a note from a file. `id` is set when it was sent before.
    Create {
        id: Option<String>,
        path: String,
        title: String,
        archived: bool,
        content: Content,
    },
    /// Move the note to Keep's trash: its file was removed.
    Trash { id: String, path: String },
}

impl Action {
    /// Whether this changes Keep.
    pub fn uploads(&self) -> bool {
        matches!(
            self,
            Action::Upload { .. } | Action::Create { .. } | Action::Trash { .. }
        )
    }
}

/// What the base becomes once a step's actions are all done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Then {
    Keep(Base),
    Forget,
}

/// The actions for one note, in order, and the base they lead to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// `None` for a note that has no ID yet.
    pub id: Option<String>,
    pub actions: Vec<Action>,
    pub then: Then,
}

/// A change in the folder that was not sent, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Waiting {
    /// `upload`, `create` or `trash`.
    pub action: &'static str,
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub steps: Vec<Step>,
    /// Not sent because the sync only downloads, or the file is still
    /// being written.
    pub pending: Vec<Waiting>,
    /// Not sent because the change looks like a mistake.
    pub held: Vec<Waiting>,
    pub warnings: Vec<String>,
    /// `(removals, notes)` when the removals are more than a sync does
    /// unasked.
    pub too_many: Option<(usize, usize)>,
    /// Another round has work this one made: a conflicted copy to send.
    pub again: bool,
}

pub fn in_archive(path: &str) -> bool {
    path.strip_prefix(ARCHIVE).is_some_and(|rest| rest.starts_with('/'))
}

/// The file's name without its folder.
pub fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The file's name without its folder or `.md`.
pub fn stem_of(path: &str) -> &str {
    let name = name_of(path);
    name.strip_suffix(".md").unwrap_or(name)
}

fn join(archived: bool, name: &str) -> String {
    if archived {
        format!("{ARCHIVE}/{name}")
    } else {
        name.to_string()
    }
}

/// A title made safe for a file name: no `/` or control characters, not
/// hidden, not over-long; `Untitled` when nothing is left.
pub fn safe_stem(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| match c {
            '/' | '\\' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = cleaned.trim_start_matches('.').trim();
    let cut: String = cleaned.chars().take(STEM_MAX).collect();
    let cut = cut.trim();
    if cut.is_empty() {
        "Untitled".to_string()
    } else {
        cut.to_string()
    }
}

/// The file stem for a note: its title, or the start of its first line
/// when it has none.
pub fn stem_for(title: &str, content: &Content) -> String {
    if !title.trim().is_empty() {
        return safe_stem(title);
    }
    let line = content.first_line();
    if line.chars().count() <= FIRST_LINE_MAX {
        return safe_stem(line);
    }
    let cut: String = line.chars().take(FIRST_LINE_MAX).collect();
    // Back to a whole word, when there is one to go back to.
    let cut = match cut.rfind(' ') {
        Some(at) if at > FIRST_LINE_MAX / 2 => &cut[..at],
        _ => &cut,
    };
    safe_stem(cut)
}

/// The names in use, compared without case: two notes whose titles differ
/// only by case must not share a file on a file system that ignores it.
#[derive(Debug, Default)]
struct Taken(BTreeSet<String>);

impl Taken {
    fn has(&self, path: &str) -> bool {
        self.0.contains(&path.to_lowercase())
    }

    fn claim(&mut self, path: &str) {
        self.0.insert(path.to_lowercase());
    }

    /// `stem.md`, or `stem 2.md`, `stem 3.md`, … when that is in use; the
    /// path is claimed. `own` is a path the caller's file already has.
    fn free(&mut self, archived: bool, stem: &str, own: Option<&str>) -> String {
        let mut n = 1;
        loop {
            let name = if n == 1 {
                format!("{stem}.md")
            } else {
                format!("{stem} {n}.md")
            };
            let path = join(archived, &name);
            if !self.has(&path) || own.is_some_and(|o| o.eq_ignore_ascii_case(&path)) {
                self.claim(&path);
                return path;
            }
            n += 1;
        }
    }

    /// `name (conflicted copy <host> <date>).md` beside `path`, claimed.
    fn conflicted(&mut self, path: &str, host: &str, date: &str) -> String {
        let mut n = 1;
        loop {
            let suffix = if n == 1 { String::new() } else { format!(" {n}") };
            let name = format!("{} (conflicted copy {host} {date}{suffix}).md", stem_of(path));
            let copy = join(in_archive(path), &name);
            if !self.has(&copy) {
                self.claim(&copy);
                return copy;
            }
            n += 1;
        }
    }
}

/// Which new file is which note whose file is gone. A pair is more than
/// half alike ([`markdown::likeness`]), the most alike first, and a file
/// that only changed folder (the same name) before one that was renamed.
/// A file or note as alike to two is nobody's: both ends are `ambiguous`.
pub struct Renames {
    /// Note ID to the index of its file among `files`.
    pub pairs: BTreeMap<String, usize>,
    pub ambiguous_ids: BTreeSet<String>,
    pub ambiguous_files: BTreeSet<usize>,
}

pub fn renames(missing: &[(&String, &Base)], files: &[&Local]) -> Renames {
    let mut candidates: Vec<(f64, usize, usize)> = Vec::new();
    for (m, (_, base)) in missing.iter().enumerate() {
        for (f, file) in files.iter().enumerate() {
            let score = markdown::likeness(&base.content, &markdown::parse(base.content.kind(), &file.text));
            if score > 0.5 {
                let same_name = name_of(&base.path) == name_of(&file.path);
                candidates.push((score + f64::from(u8::from(same_name)), m, f));
            }
        }
    }
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut out = Renames {
        pairs: BTreeMap::new(),
        ambiguous_ids: BTreeSet::new(),
        ambiguous_files: BTreeSet::new(),
    };
    let mut used_m = BTreeSet::new();
    let mut used_f = BTreeSet::new();
    for &(score, m, f) in &candidates {
        if used_m.contains(&m) || used_f.contains(&f) {
            continue;
        }
        let rival = candidates.iter().any(|&(s, m2, f2)| {
            s == score
                && (m2, f2) != (m, f)
                && ((m2 == m && !used_f.contains(&f2)) || (f2 == f && !used_m.contains(&m2)))
        });
        used_m.insert(m);
        used_f.insert(f);
        if rival {
            out.ambiguous_ids.insert(missing[m].0.clone());
            out.ambiguous_files.insert(f);
        } else {
            out.pairs.insert(missing[m].0.clone(), f);
        }
    }
    // The rivals of an ambiguous pair are as unsure as it is.
    for &(_, m, f) in &candidates {
        let id = missing[m].0;
        if out.ambiguous_ids.contains(id) && !out.pairs.values().any(|&p| p == f) {
            out.ambiguous_files.insert(f);
        }
        if out.ambiguous_files.contains(&f) && !out.pairs.contains_key(id) {
            out.ambiguous_ids.insert(id.clone());
        }
    }
    out
}

fn base_of(remote: &Remote, path: String) -> Base {
    Base {
        path,
        title: remote.title.clone(),
        archived: remote.archived,
        content: remote.content.clone(),
        pending: false,
    }
}

/// See the module's comment for the rules. `blocked` are paths that exist
/// but could not be read.
pub fn plan(
    base: &BTreeMap<String, Base>,
    remote: &[Remote],
    local: &[Local],
    blocked: &BTreeSet<String>,
    opts: &Options,
) -> Plan {
    let mut out = Plan::default();
    let remote_by_id: BTreeMap<&str, &Remote> = remote.iter().map(|r| (r.id.as_str(), r)).collect();
    let local_by_path: BTreeMap<&str, &Local> = local.iter().map(|l| (l.path.as_str(), l)).collect();
    let mut taken = Taken::default();
    for path in local.iter().map(|l| &l.path).chain(blocked) {
        taken.claim(path);
    }
    let known: BTreeSet<&str> = base.values().map(|b| b.path.as_str()).collect();

    let strangers: Vec<&Local> = local.iter().filter(|l| !known.contains(l.path.as_str())).collect();
    let missing: Vec<(&String, &Base)> = base
        .iter()
        .filter(|(_, b)| !local_by_path.contains_key(b.path.as_str()) && !blocked.contains(&b.path))
        .collect();
    let renamed = renames(&missing, &strangers);
    let moved: BTreeMap<&str, &Local> = renamed
        .pairs
        .iter()
        .map(|(id, &f)| (id.as_str(), strangers[f]))
        .collect();
    let mut new_files: Vec<&Local> = strangers
        .iter()
        .enumerate()
        .filter(|(f, _)| !renamed.pairs.values().any(|p| p == f))
        .filter(|(f, file)| {
            if renamed.ambiguous_files.contains(f) {
                out.held.push(Waiting {
                    action: "create",
                    path: file.path.clone(),
                    reason: "it is as like two notes whose files are gone as either; put one file back".to_string(),
                });
                return false;
            }
            true
        })
        .map(|(_, file)| *file)
        .collect();
    // A removed file may be one of these under a new name, not yet whole.
    let fresh_stranger = strangers.iter().any(|l| l.fresh);

    let wait = |action: &'static str, path: &str| Waiting {
        action,
        path: path.to_string(),
        reason: "the file is still being written".to_string(),
    };
    let download_only = |action: &'static str, path: &str| Waiting {
        action,
        path: path.to_string(),
        reason: "this sync only downloads".to_string(),
    };
    let mut trashes: Vec<Step> = Vec::new();

    for (id, base) in base {
        let here = local_by_path
            .get(base.path.as_str())
            .or_else(|| moved.get(id.as_str()))
            .copied();
        if blocked.contains(&base.path) {
            continue;
        }
        if renamed.ambiguous_ids.contains(id) {
            out.held.push(Waiting {
                action: "trash",
                path: base.path.clone(),
                reason: "its file is gone and a new file is as like it as another note; put the file back".to_string(),
            });
            continue;
        }
        if let Some(l) = here.filter(|l| l.fresh) {
            out.pending.push(wait("upload", &l.path));
            continue;
        }
        let remote = remote_by_id.get(id.as_str()).copied();

        // Sent before, and Keep does not have it: the answer was lost, or
        // the run was killed. Sent again under the same ID.
        if base.pending && remote.is_none() {
            match here {
                None => out.steps.push(Step {
                    id: Some(id.clone()),
                    actions: vec![],
                    then: Then::Forget,
                }),
                Some(l) if opts.download_only => out.pending.push(download_only("create", &l.path)),
                Some(l) => {
                    let content = markdown::parse(base.content.kind(), &l.text);
                    let made = Base {
                        path: l.path.clone(),
                        title: stem_of(&l.path).to_string(),
                        archived: in_archive(&l.path),
                        content: content.clone(),
                        pending: false,
                    };
                    out.steps.push(Step {
                        id: Some(id.clone()),
                        actions: vec![Action::Create {
                            id: Some(id.clone()),
                            path: made.path.clone(),
                            title: made.title.clone(),
                            archived: made.archived,
                            content,
                        }],
                        then: Then::Keep(made),
                    });
                }
            }
            continue;
        }

        let Some(r) = remote.filter(|r| !r.trashed) else {
            let mut actions = Vec::new();
            match here {
                None => {}
                Some(l) if markdown::parse(base.content.kind(), &l.text) == base.content => {
                    actions.push(Action::Remove {
                        path: l.path.clone(),
                        expect: l.text.clone(),
                    });
                }
                Some(l) => {
                    out.warnings.push(format!(
                        "{}: its note was trashed in Keep, but the file has changes that were never sent; \
                         it stays and becomes a new note",
                        l.path
                    ));
                    out.again |= !opts.download_only;
                }
            }
            out.steps.push(Step {
                id: Some(id.clone()),
                actions,
                then: Then::Forget,
            });
            continue;
        };

        let remote_content = r.content != base.content;
        let remote_title = r.title != base.title;
        let remote_archived = r.archived != base.archived;

        let Some(l) = here else {
            if remote_content || remote_title || remote_archived {
                // An edit beats a delete: the note comes back.
                let stem = if remote_title || base.path.is_empty() {
                    stem_for(&r.title, &r.content)
                } else {
                    stem_of(&base.path).to_string()
                };
                let path = taken.free(r.archived, &stem, None);
                out.steps.push(Step {
                    id: Some(id.clone()),
                    actions: vec![Action::Write {
                        path: path.clone(),
                        content: r.content.clone(),
                        expect: None,
                    }],
                    then: Then::Keep(base_of(r, path)),
                });
            } else if opts.download_only {
                out.pending.push(download_only("trash", &base.path));
            } else if fresh_stranger {
                out.pending.push(wait("trash", &base.path));
            } else {
                trashes.push(Step {
                    id: Some(id.clone()),
                    actions: vec![Action::Trash {
                        id: id.clone(),
                        path: base.path.clone(),
                    }],
                    then: Then::Forget,
                });
            }
            continue;
        };

        // A note that changed kind in Keep is read as what it was: the
        // file then differs from Keep's version, as it should.
        let local_content = markdown::parse(base.content.kind(), &l.text);
        let local_changed = local_content != base.content;
        let local_moved = l.path != base.path;

        if local_changed && remote_content && local_content != r.content {
            let copy = taken.conflicted(&l.path, &opts.host, &opts.date);
            let stem = if remote_title {
                stem_for(&r.title, &r.content)
            } else {
                stem_of(&base.path).to_string()
            };
            let path = taken.free(r.archived, &stem, Some(&l.path));
            out.steps.push(Step {
                id: Some(id.clone()),
                actions: vec![
                    Action::SetAside {
                        from: l.path.clone(),
                        to: copy,
                    },
                    Action::Write {
                        path: path.clone(),
                        content: r.content.clone(),
                        expect: None,
                    },
                ],
                then: Then::Keep(base_of(r, path)),
            });
            out.again |= !opts.download_only;
            continue;
        }

        // What the file's new name or folder asks of the note, where Keep
        // did not change the same thing.
        let push_title = (local_moved && !remote_title && stem_of(&l.path) != stem_of(&base.path))
            .then(|| stem_of(&l.path).to_string());
        let push_archived =
            (local_moved && !remote_archived && in_archive(&l.path) != base.archived).then(|| in_archive(&l.path));
        let push_content = (local_changed && !remote_content).then(|| local_content.clone());
        let sends = push_title.is_some() || push_archived.is_some() || push_content.is_some();

        if push_content.is_some()
            && !opts.yes
            && let Some(reason) = markdown::suspicious(&base.content, &local_content)
        {
            out.held.push(Waiting {
                action: "upload",
                path: l.path.clone(),
                reason: reason.to_string(),
            });
            continue;
        }
        if sends && opts.download_only {
            out.pending.push(download_only("upload", &l.path));
            // Keep's text still comes down when only the file's name
            // changed here; the base keeps the old path, so the rename is
            // still seen by a sync that sends.
            if remote_content && !local_changed {
                out.steps.push(Step {
                    id: Some(id.clone()),
                    actions: vec![Action::Write {
                        path: l.path.clone(),
                        content: r.content.clone(),
                        expect: Some(l.text.clone()),
                    }],
                    then: Then::Keep(Base {
                        content: r.content.clone(),
                        ..base.clone()
                    }),
                });
            }
            continue;
        }

        let title = push_title.clone().unwrap_or_else(|| r.title.clone());
        let archived = push_archived.unwrap_or(r.archived);
        let name = if remote_title {
            format!("{}.md", stem_for(&r.title, &r.content))
        } else {
            name_of(&l.path).to_string()
        };
        let path = if name == name_of(&l.path) && archived == in_archive(&l.path) {
            l.path.clone()
        } else {
            taken.free(archived, name.strip_suffix(".md").unwrap_or(&name), Some(&l.path))
        };

        let mut actions = Vec::new();
        if sends {
            actions.push(Action::Upload {
                id: id.clone(),
                path: l.path.clone(),
                title: push_title,
                archived: push_archived,
                content: push_content,
            });
        }
        if path != l.path {
            actions.push(Action::Move {
                from: l.path.clone(),
                to: path.clone(),
            });
        }
        if remote_content && local_content != r.content {
            actions.push(Action::Write {
                path: path.clone(),
                content: r.content.clone(),
                expect: Some(l.text.clone()),
            });
        }
        let then = Base {
            path,
            title,
            archived,
            content: if local_changed {
                local_content
            } else {
                r.content.clone()
            },
            pending: false,
        };
        if !actions.is_empty() || then != *base {
            out.steps.push(Step {
                id: Some(id.clone()),
                actions,
                then: Then::Keep(then),
            });
        }
    }

    // Notes the folder has not met.
    for r in remote.iter().filter(|r| !r.trashed && !base.contains_key(&r.id)) {
        let stem = stem_for(&r.title, &r.content);
        let wanted = join(r.archived, &format!("{stem}.md"));
        // A file already there that says the same is this note's: a folder
        // synced before whose state was lost is taken up, not doubled.
        let same = new_files
            .iter()
            .position(|l| l.path == wanted && markdown::parse(r.content.kind(), &l.text) == r.content);
        if let Some(at) = same {
            new_files.remove(at);
            out.steps.push(Step {
                id: Some(r.id.clone()),
                actions: vec![],
                then: Then::Keep(base_of(r, wanted)),
            });
            continue;
        }
        let path = taken.free(r.archived, &stem, None);
        out.steps.push(Step {
            id: Some(r.id.clone()),
            actions: vec![Action::Write {
                path: path.clone(),
                content: r.content.clone(),
                expect: None,
            }],
            then: Then::Keep(base_of(r, path)),
        });
    }

    for l in new_files {
        if l.fresh {
            out.pending.push(wait("create", &l.path));
        } else if opts.download_only {
            out.pending.push(download_only("create", &l.path));
        } else {
            let content = markdown::parse_new(&l.text);
            let made = Base {
                path: l.path.clone(),
                title: stem_of(&l.path).to_string(),
                archived: in_archive(&l.path),
                content: content.clone(),
                pending: false,
            };
            out.steps.push(Step {
                id: None,
                actions: vec![Action::Create {
                    id: None,
                    path: made.path.clone(),
                    title: made.title.clone(),
                    archived: made.archived,
                    content,
                }],
                then: Then::Keep(made),
            });
        }
    }

    let (n, notes) = (trashes.len(), base.len());
    if !opts.yes && ((n > 3 && n * 2 > notes) || (n >= 2 && n == notes)) {
        out.too_many = Some((n, notes));
    }
    out.steps.extend(trashes);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::Item;

    fn text(s: &str) -> Content {
        Content::Text(s.to_string())
    }

    fn base(path: &str, title: &str, content: &str) -> Base {
        Base {
            path: path.to_string(),
            title: title.to_string(),
            archived: in_archive(path),
            content: text(content),
            pending: false,
        }
    }

    fn remote(id: &str, title: &str, content: &str) -> Remote {
        Remote {
            id: id.to_string(),
            title: title.to_string(),
            archived: false,
            trashed: false,
            content: text(content),
        }
    }

    fn file(path: &str, text: &str) -> Local {
        Local {
            path: path.to_string(),
            text: text.to_string(),
            fresh: false,
        }
    }

    fn opts() -> Options {
        Options {
            host: "desk".into(),
            date: "2026-11-23".into(),
            ..Options::default()
        }
    }

    fn run(bases: &[(&str, Base)], remote: &[Remote], local: &[Local], opts: &Options) -> Plan {
        let base: BTreeMap<String, Base> = bases.iter().map(|(id, b)| (id.to_string(), b.clone())).collect();
        plan(&base, remote, local, &BTreeSet::new(), opts)
    }

    /// One note in step: `Plan.md` holding "hello".
    fn in_step() -> (Vec<(&'static str, Base)>, Vec<Remote>, Vec<Local>) {
        (
            vec![("n1", base("Plan.md", "Plan", "hello"))],
            vec![remote("n1", "Plan", "hello")],
            vec![file("Plan.md", "hello\n")],
        )
    }

    #[test]
    fn in_step_means_nothing_to_do() {
        let (b, r, l) = in_step();
        assert_eq!(run(&b, &r, &l, &opts()), Plan::default());
    }

    #[test]
    fn a_first_sync_writes_every_live_note_and_no_trashed_one() {
        let mut archived = remote("n2", "Old", "kept");
        archived.archived = true;
        let mut trashed = remote("n3", "Gone", "x");
        trashed.trashed = true;
        let untitled = remote("n4", "", "\nfirst line of an untitled note\nmore");
        let p = run(
            &[],
            &[remote("n1", "Plan", "hello"), archived, trashed, untitled],
            &[],
            &opts(),
        );
        let paths: Vec<&str> = p
            .steps
            .iter()
            .map(|s| match &s.actions[0] {
                Action::Write { path, expect: None, .. } => path.as_str(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            paths,
            ["Plan.md", "Archive/Old.md", "first line of an untitled note.md"]
        );
    }

    #[test]
    fn notes_of_one_title_get_distinct_files() {
        let p = run(
            &[],
            &[
                remote("n1", "Plan", "a"),
                remote("n2", "plan", "b"),
                remote("n3", "Plan", "c"),
            ],
            &[],
            &opts(),
        );
        let paths: Vec<String> = p
            .steps
            .iter()
            .map(|s| match &s.then {
                Then::Keep(b) => b.path.clone(),
                Then::Forget => panic!(),
            })
            .collect();
        assert_eq!(paths, ["Plan.md", "plan 2.md", "Plan 3.md"]);
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(safe_stem("Work/Home"), "Work-Home");
        assert_eq!(safe_stem(" .hidden "), "hidden");
        assert_eq!(safe_stem("a\nb\tc"), "a b c");
        assert_eq!(safe_stem(""), "Untitled");
        assert_eq!(safe_stem(&"x".repeat(300)).chars().count(), STEM_MAX);
        let long = "word ".repeat(40);
        let stem = stem_for("", &text(&long));
        assert!(
            stem.chars().count() <= FIRST_LINE_MAX && stem.ends_with("word"),
            "{stem}"
        );
        assert_eq!(
            stem_for(
                "",
                &Content::List(vec![Item {
                    text: "Milk".into(),
                    checked: false,
                    indented: false
                }])
            ),
            "Milk"
        );
    }

    #[test]
    fn a_remote_edit_is_written_to_the_file() {
        let (b, _, l) = in_step();
        let p = run(&b, &[remote("n1", "Plan", "hello there")], &l, &opts());
        assert_eq!(
            p.steps,
            vec![Step {
                id: Some("n1".into()),
                actions: vec![Action::Write {
                    path: "Plan.md".into(),
                    content: text("hello there"),
                    expect: Some("hello\n".into()),
                }],
                then: Then::Keep(base("Plan.md", "Plan", "hello there")),
            }]
        );
    }

    #[test]
    fn a_local_edit_is_sent() {
        let (b, r, _) = in_step();
        let p = run(&b, &r, &[file("Plan.md", "hello, edited\n")], &opts());
        assert_eq!(
            p.steps,
            vec![Step {
                id: Some("n1".into()),
                actions: vec![Action::Upload {
                    id: "n1".into(),
                    path: "Plan.md".into(),
                    title: None,
                    archived: None,
                    content: Some(text("hello, edited")),
                }],
                then: Then::Keep(base("Plan.md", "Plan", "hello, edited")),
            }]
        );
        // A final newline more or less is not an edit.
        assert_eq!(run(&b, &r, &[file("Plan.md", "hello")], &opts()), Plan::default());
    }

    #[test]
    fn both_edited_keeps_both_as_a_conflicted_copy() {
        let (b, _, _) = in_step();
        let p = run(
            &b,
            &[remote("n1", "Plan", "theirs")],
            &[file("Plan.md", "mine\n")],
            &opts(),
        );
        assert_eq!(
            p.steps,
            vec![Step {
                id: Some("n1".into()),
                actions: vec![
                    Action::SetAside {
                        from: "Plan.md".into(),
                        to: "Plan (conflicted copy desk 2026-11-23).md".into(),
                    },
                    Action::Write {
                        path: "Plan.md".into(),
                        content: text("theirs"),
                        expect: None,
                    },
                ],
                then: Then::Keep(base("Plan.md", "Plan", "theirs")),
            }]
        );
        assert!(p.again, "the conflicted copy is sent in the next round");

        // The next round: the copy is a new file, so a new note.
        let p = run(
            &[("n1", base("Plan.md", "Plan", "theirs"))],
            &[remote("n1", "Plan", "theirs")],
            &[
                file("Plan.md", "theirs\n"),
                file("Plan (conflicted copy desk 2026-11-23).md", "mine\n"),
            ],
            &opts(),
        );
        assert_eq!(p.steps.len(), 1);
        assert!(matches!(
            &p.steps[0].actions[0],
            Action::Create { title, content, .. }
                if title == "Plan (conflicted copy desk 2026-11-23)" && *content == text("mine")
        ));
    }

    #[test]
    fn both_edited_to_the_same_text_is_in_step() {
        let (b, _, _) = in_step();
        let p = run(
            &b,
            &[remote("n1", "Plan", "same")],
            &[file("Plan.md", "same\n")],
            &opts(),
        );
        assert_eq!(
            p.steps,
            vec![Step {
                id: Some("n1".into()),
                actions: vec![],
                then: Then::Keep(base("Plan.md", "Plan", "same")),
            }]
        );
        assert!(!p.again);
    }

    #[test]
    fn a_new_file_becomes_a_note_titled_after_it() {
        let (b, r, mut l) = in_step();
        l.push(file("Archive/Idea.md", "a thought\n"));
        l.push(file("Shopping.md", "- [ ] Milk\n- [x] Bread\n"));
        let p = run(&b, &r, &l, &opts());
        assert_eq!(p.steps.len(), 2);
        assert!(matches!(
            &p.steps[0].actions[0],
            Action::Create { id: None, title, archived: true, content, .. }
                if title == "Idea" && *content == text("a thought")
        ));
        assert!(matches!(
            &p.steps[1].actions[0],
            Action::Create { title, archived: false, content: Content::List(items), .. }
                if title == "Shopping" && items.len() == 2 && items[1].checked
        ));
    }

    #[test]
    fn a_deleted_file_trashes_its_note() {
        let (b, r, _) = in_step();
        let p = run(&b, &r, &[], &opts());
        assert_eq!(
            p.steps,
            vec![Step {
                id: Some("n1".into()),
                actions: vec![Action::Trash {
                    id: "n1".into(),
                    path: "Plan.md".into()
                }],
                then: Then::Forget,
            }]
        );
        assert_eq!(p.too_many, None);
    }

    #[test]
    fn an_edit_in_keep_beats_a_deleted_file() {
        let (b, _, _) = in_step();
        let p = run(&b, &[remote("n1", "Plan", "edited in Keep")], &[], &opts());
        assert_eq!(
            p.steps[0].actions,
            vec![Action::Write {
                path: "Plan.md".into(),
                content: text("edited in Keep"),
                expect: None,
            }]
        );
    }

    fn many(n: usize) -> (Vec<(&'static str, Base)>, Vec<Remote>, Vec<Local>) {
        const IDS: [&str; 8] = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let mut out = (vec![], vec![], vec![]);
        for id in &IDS[..n] {
            let text = format!("text of note {id}");
            out.0.push((*id, base(&format!("{id}.md"), id, &text)));
            out.1.push(remote(id, id, &text));
            out.2.push(file(&format!("{id}.md"), &format!("{text}\n")));
        }
        out
    }

    #[test]
    fn many_deleted_files_at_once_need_yes() {
        let (b, r, l) = many(8);
        // Three of eight: believed.
        assert_eq!(run(&b, &r, &l[3..], &opts()).too_many, None);
        // Four of eight is not more than half; five is.
        assert_eq!(run(&b, &r, &l[4..], &opts()).too_many, None);
        let p = run(&b, &r, &l[5..], &opts());
        assert_eq!(p.too_many, Some((5, 8)));
        assert_eq!(p.steps.len(), 5, "still listed, for a dry run");
        let yes = Options { yes: true, ..opts() };
        assert_eq!(run(&b, &r, &l[5..], &yes).too_many, None);

        // An emptied folder, however few notes it had.
        let (b, r, _) = many(2);
        assert_eq!(run(&b, &r, &[], &opts()).too_many, Some((2, 2)));
    }

    #[test]
    fn an_emptied_or_cut_off_file_is_held_not_sent() {
        let long = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight";
        let b = vec![("n1", base("Plan.md", "Plan", long))];
        let r = vec![remote("n1", "Plan", long)];
        for cut in ["", "one\ntwo\n"] {
            let p = run(&b, &r, &[file("Plan.md", cut)], &opts());
            assert_eq!(p.steps, vec![], "{cut:?}");
            assert_eq!(p.held.len(), 1);
            assert_eq!((p.held[0].action, p.held[0].path.as_str()), ("upload", "Plan.md"));

            let yes = Options { yes: true, ..opts() };
            let p = run(&b, &r, &[file("Plan.md", cut)], &yes);
            assert!(matches!(&p.steps[0].actions[0], Action::Upload { .. }));
            assert_eq!(p.held, vec![]);
        }
    }

    #[test]
    fn a_title_change_in_keep_renames_the_file() {
        let (b, _, l) = in_step();
        let p = run(&b, &[remote("n1", "Plan B", "hello")], &l, &opts());
        assert_eq!(
            p.steps,
            vec![Step {
                id: Some("n1".into()),
                actions: vec![Action::Move {
                    from: "Plan.md".into(),
                    to: "Plan B.md".into()
                }],
                then: Then::Keep(base("Plan B.md", "Plan B", "hello")),
            }]
        );
        // With an edit to the text as well: renamed, then written.
        let p = run(&b, &[remote("n1", "Plan B", "new")], &l, &opts());
        assert_eq!(p.steps[0].actions.len(), 2);
        assert!(matches!(&p.steps[0].actions[1], Action::Write { path, .. } if path == "Plan B.md"));
    }

    #[test]
    fn archiving_in_keep_moves_the_file_and_back() {
        let (b, _, l) = in_step();
        let mut archived = remote("n1", "Plan", "hello");
        archived.archived = true;
        let p = run(&b, std::slice::from_ref(&archived), &l, &opts());
        assert_eq!(
            p.steps[0].actions,
            vec![Action::Move {
                from: "Plan.md".into(),
                to: "Archive/Plan.md".into()
            }]
        );
        let b = vec![("n1", base("Archive/Plan.md", "Plan", "hello"))];
        let p = run(
            &b,
            &[remote("n1", "Plan", "hello")],
            &[file("Archive/Plan.md", "hello\n")],
            &opts(),
        );
        assert_eq!(
            p.steps[0].actions,
            vec![Action::Move {
                from: "Archive/Plan.md".into(),
                to: "Plan.md".into()
            }]
        );
    }

    #[test]
    fn a_renamed_file_retitles_its_note_and_a_moved_one_archives_it() {
        let (b, r, _) = in_step();
        let p = run(&b, &r, &[file("Plan B.md", "hello\n")], &opts());
        assert_eq!(
            p.steps,
            vec![Step {
                id: Some("n1".into()),
                actions: vec![Action::Upload {
                    id: "n1".into(),
                    path: "Plan B.md".into(),
                    title: Some("Plan B".into()),
                    archived: None,
                    content: None,
                }],
                then: Then::Keep(base("Plan B.md", "Plan B", "hello")),
            }]
        );
        let p = run(&b, &r, &[file("Archive/Plan.md", "hello, and edited\n")], &opts());
        assert_eq!(
            p.steps[0].actions,
            vec![Action::Upload {
                id: "n1".into(),
                path: "Archive/Plan.md".into(),
                title: None,
                archived: Some(true),
                content: Some(text("hello, and edited")),
            }]
        );
    }

    #[test]
    fn a_new_file_unlike_the_missing_note_is_a_new_note_and_a_trash() {
        let (b, r, _) = in_step();
        let p = run(&b, &r, &[file("Other.md", "nothing in common\n")], &opts());
        assert!(matches!(&p.steps[0].actions[0], Action::Create { .. }));
        assert!(matches!(&p.steps[1].actions[0], Action::Trash { .. }));
    }

    #[test]
    fn a_file_as_like_two_missing_notes_changes_nothing() {
        let b = vec![
            ("n1", base("A.md", "A", "same text")),
            ("n2", base("B.md", "B", "same text")),
        ];
        let r = vec![remote("n1", "A", "same text"), remote("n2", "B", "same text")];
        let p = run(&b, &r, &[file("C.md", "same text\n")], &opts());
        assert_eq!(p.steps, vec![]);
        assert_eq!(p.held.len(), 3, "{:?}", p.held);
    }

    #[test]
    fn a_note_trashed_in_keep_takes_its_unchanged_file() {
        let (b, _, l) = in_step();
        let mut trashed = remote("n1", "Plan", "hello");
        trashed.trashed = true;
        for r in [vec![trashed], vec![]] {
            let p = run(&b, &r, &l, &opts());
            assert_eq!(
                p.steps,
                vec![Step {
                    id: Some("n1".into()),
                    actions: vec![Action::Remove {
                        path: "Plan.md".into(),
                        expect: "hello\n".into()
                    }],
                    then: Then::Forget,
                }]
            );
        }
    }

    #[test]
    fn a_note_trashed_in_keep_leaves_an_edited_file_to_become_a_new_note() {
        let (b, _, _) = in_step();
        let p = run(&b, &[], &[file("Plan.md", "edited here\n")], &opts());
        assert_eq!(
            p.steps,
            vec![Step {
                id: Some("n1".into()),
                actions: vec![],
                then: Then::Forget,
            }]
        );
        assert_eq!(p.warnings.len(), 1);
        assert!(p.again);
    }

    #[test]
    fn download_only_sends_nothing_and_says_what_waits() {
        let (mut b, mut r, _) = in_step();
        b.push(("n2", base("Gone.md", "Gone", "bye")));
        r.push(remote("n2", "Gone", "bye"));
        r.push(remote("n3", "New in Keep", "hi"));
        let only = Options {
            download_only: true,
            ..opts()
        };
        let p = run(&b, &r, &[file("Plan.md", "edited\n"), file("New.md", "new\n")], &only);
        assert!(p.steps.iter().flat_map(|s| &s.actions).all(|a| !a.uploads()));
        assert_eq!(p.steps.len(), 1, "Keep's new note still comes down");
        let mut waiting: Vec<(&str, &str)> = p.pending.iter().map(|w| (w.action, w.path.as_str())).collect();
        waiting.sort_unstable();
        assert_eq!(
            waiting,
            [("create", "New.md"), ("trash", "Gone.md"), ("upload", "Plan.md")]
        );
        assert!(!p.again);
    }

    #[test]
    fn a_folder_whose_state_was_lost_is_taken_up_not_doubled() {
        let p = run(
            &[],
            &[remote("n1", "Plan", "hello"), remote("n2", "Other", "theirs")],
            &[file("Plan.md", "hello\n"), file("Other.md", "mine\n")],
            &opts(),
        );
        assert_eq!(
            p.steps[0],
            Step {
                id: Some("n1".into()),
                actions: vec![],
                then: Then::Keep(base("Plan.md", "Plan", "hello")),
            }
        );
        // A file of the name that says something else is kept beside Keep's.
        assert!(matches!(&p.steps[1].actions[0], Action::Write { path, .. } if path == "Other 2.md"));
        assert!(matches!(&p.steps[2].actions[0], Action::Create { path, .. } if path == "Other.md"));
    }

    #[test]
    fn a_note_sent_and_never_seen_in_keep_is_sent_again_under_its_id() {
        let mut sent = base("New.md", "New", "text");
        sent.pending = true;
        let p = run(&[("n9", sent.clone())], &[], &[file("New.md", "text\n")], &opts());
        assert!(matches!(
            &p.steps[0].actions[0],
            Action::Create { id: Some(id), .. } if id == "n9"
        ));
        // Keep has it after all: in step, and no longer pending.
        let p = run(
            &[("n9", sent)],
            &[remote("n9", "New", "text")],
            &[file("New.md", "text\n")],
            &opts(),
        );
        assert_eq!(p.steps[0].actions, vec![]);
        assert_eq!(p.steps[0].then, Then::Keep(base("New.md", "New", "text")));
    }

    #[test]
    fn an_unreadable_file_is_not_a_deleted_one() {
        let (b, r, _) = in_step();
        let base: BTreeMap<String, Base> = b.iter().map(|(id, b)| (id.to_string(), b.clone())).collect();
        let blocked = BTreeSet::from(["Plan.md".to_string()]);
        assert_eq!(plan(&base, &r, &[], &blocked, &opts()), Plan::default());
    }

    #[test]
    fn a_file_still_being_written_waits_and_holds_back_removals() {
        let (b, r, _) = in_step();
        let mut half = file("Plan.md", "hel");
        half.fresh = true;
        let p = run(&b, &r, &[half], &opts());
        assert_eq!(p.steps, vec![]);
        assert_eq!(p.pending.len(), 1);

        let mut new = file("Unrelated.md", "x");
        new.fresh = true;
        let p = run(&b, &r, &[new], &opts());
        assert_eq!(p.steps, vec![]);
        let waiting: Vec<&str> = p.pending.iter().map(|w| w.action).collect();
        assert_eq!(waiting, ["trash", "create"]);
    }

    #[test]
    fn a_checklist_edit_is_sent_as_a_checklist() {
        let items = |ticked: bool| {
            Content::List(vec![Item {
                text: "Milk".into(),
                checked: ticked,
                indented: false,
            }])
        };
        let b = vec![(
            "l1",
            Base {
                path: "Shop.md".into(),
                title: "Shop".into(),
                archived: false,
                content: items(false),
                pending: false,
            },
        )];
        let r = vec![Remote {
            id: "l1".into(),
            title: "Shop".into(),
            archived: false,
            trashed: false,
            content: items(false),
        }];
        let p = run(&b, &r, &[file("Shop.md", "- [x] Milk\n")], &opts());
        assert!(matches!(
            &p.steps[0].actions[0],
            Action::Upload { content: Some(c), .. } if *c == items(true)
        ));
    }
}
