# google-keep

Keeps the notes of a personal Google Keep account as Markdown files in `~/Documents/Keep`, in step
with Keep both ways. There is no window: the notes are files, read and written with anything, and
the `google-keep` command only syncs, reports, and turns the background sync on and off.

Google's public Keep API is for Workspace accounts only, so this speaks the protocol of Keep's
phone app (one call, `POST notes/v1/changes`), ported from
[gkeepapi](https://github.com/kiwiz/gkeepapi) 0.17.1. The sign-in is `google-session`'s.

## The folder

```text
~/Documents/Keep/
  Shopping.md            a checklist
  Plan for May.md        a text note
  Archive/
    Old ideas.md         an archived note
```

- One `.md` file per note. **The file's name is the note's title** (made safe for a file name: `/`
  becomes `-`, at most 100 characters). An untitled note is named after the start of its first
  line, `Untitled` when it has none. Two notes of one name are `Name.md` and `Name 2.md`.
- **A text note's file is the note's text and nothing else**, with one final newline.
- **A checklist's file is one checkbox line per item**: `- [ ]` or `- [x]`, an item under another
  indented by four spaces (Keep nests one level). The lines are in Keep's order.
- **Archived notes are in `Archive/`.** Trashed notes have no file.
- The files hold no IDs. What ties a file to its note is the state file
  (`~/.local/share/google-keep/state.json`): each note's path, title and content when the two last
  agreed, and every node as Keep sent it.
- The folder also holds an empty `.nosync` file, put there by each sync. It keeps
  [Omacloud](https://github.com/ferdousbhai/omacloud) from syncing the folder as well: the notes
  are in Google's cloud already. It is hidden, so it is never a note.

### What a change in the folder does

| In the folder | In Keep |
| --- | --- |
| Edit a file | The note's text changes. In a checklist: tick a box and the item is ticked, add a line (a bare line of text will do) and an item is added, remove a line and its item is deleted, reorder or re-indent lines and the items follow. |
| Add a `.md` file | A new note, titled after the file. It is a checklist when every line of it is a checkbox, else a text note. In `Archive/` it is archived. |
| Rename a file | The note is retitled. |
| Move a file into or out of `Archive/` | The note is archived or unarchived. |
| Remove a file | The note goes to Keep's trash (Keep empties it after seven days). Never deleted for good. |

A line carries no ID, so an edited checklist is matched to its items by text: the same text is the
same item, then the closest remaining texts pair up (an item reworded), and what is left over was
added or removed. A renamed file is recognised by its content: a new file that is more than half a
note whose file is gone is that note's. One that is as like two such notes as either changes
nothing until one file is put back (it is listed under `held`).

### What a change in Keep does

An edited note is written to its file; a new note gets a file; a retitled note's file is renamed;
an archived note's file moves to `Archive/` (and back); a note trashed or deleted in Keep has its
file removed, when the file is as it was last synced (the text is in Keep's trash). The file is
removed outright, not moved to the desktop's trash, as icloud-reminders does with a deleted list's
file.

### Conflicts

- **Both sides edited the text**: both are kept. The file is renamed
  `Name (conflicted copy <host> <date>).md` and Keep's version takes the name. The copy is a new
  file, so the same sync makes it a note of its own. Two sides that changed to the same text are
  simply in step.
- **Edited in Keep, file removed**: the edit wins; the file comes back.
- **Trashed in Keep, file edited**: the file stays and becomes a new note (a warning says so).
- **Retitled on both sides**: Keep's title wins and the file is renamed to it.

### What keeps a bad folder from costing notes

- A sync that would trash **more than three notes that are also more than half of them, or every
  note of two or more**, does nothing and fails with `too_many_deletions`. `sync --dry-run` lists
  them; `sync --yes` goes ahead.
- **A missing folder** (a disk not mounted) is `folder_missing`, never "every file removed".
- **An emptied file**, **a file cut off to less than half its text** (what is left is the start of
  what was there, and more than three lines are gone) and **a checklist that lost more than three
  lines that are also more than half of it** are not sent. The file is left as it is and listed
  under `held` with the reason, until the file is put right or `sync --yes` sends it.
- A file that exists but cannot be read (not UTF-8, a link, over 1 MB) blocks its note: nothing is
  sent or written for it, since "not read" is not "gone".
- A file is only written over or removed if it still holds what the sync read; an edit made during
  a sync waits for the next one.
- A change is recorded as in step only after Keep's answer shows the note reading as the file
  does. A new note's ID is recorded before it is sent, so a lost answer cannot make it twice.
- The background sync leaves a file alone until it has been unchanged for ten seconds, and trashes
  nothing while a new file is that fresh (it may be a removed file under its new name).

### What is not synced

- **Colour, labels, pin, reminders, collaborators and link previews** are not in the files. They
  are never changed: an edit sends the note's JSON as Keep sent it with only the text, tick, title
  or archive flag patched, fields this code does not know included.
- **Images, drawings and recordings** stay in Keep. A note that has them syncs its text; the
  attachments are never sent, changed or removed.
- **Trashed notes** have no file.
- Only `.md` files directly in the folder and in `Archive/` are notes. Other files, other folders,
  hidden names and Syncthing conflict copies (`*.sync-conflict-*.md`) are left alone; `sync` lists
  them under `not_synced`.
- A line break inside one checklist item is shown as a space, and `\r\n` as `\n`. The note keeps
  its own form until that line is edited.
- A new note made from a file has Keep's default colour, no labels, and is not pinned.

## Command line

```text
google-keep [--dir DIR] <command>
```

Output follows the contract every tool here shares: text on a terminal, the JSON envelope
`{"ok":true,"data":…,"summary":"…"}` when piped or with `--json`; `--quiet` prints only `data`,
`--ids-only` one line per change, `--count` their number, `--styled` forces text. A failure prints
nothing on stdout: it is `{"ok":false,"error":{"code","message","hint"?}}` on one line of stderr
(or `error:`/`hint:` lines in text mode), and exit 1.

`--dir DIR` syncs another folder than `~/Documents/Keep` (for `status` and `sync`). One state
serves one folder and one account: give another folder its own state with the hidden
`--state-dir DIR`.

### `google-keep status`

Whether the background sync is on, when a sync last ran, and what went wrong. Exit 1 while signed
out (the status is printed all the same).

```json
{
  "sync": "on",
  "starts_at_login": true,
  "signed_in": true,
  "folder": "/home/me/Documents/Keep",
  "notes": 42,
  "last_sync": "2026-11-23T10:00:00Z",
  "problem": null
}
```

- `sync`: `"on"` or `"off"` (whether `google-keep.service` is running).
- `signed_in`: `true`, `false`, or `null` when the keyring could not be asked.
- `notes`: notes in step with a file.
- `last_sync`: `null` before the first sync.
- `problem`: the last sync's failure, `{"code","message","hint"}`, or `null`. Cleared by the next
  sync that works.

### `google-keep sync [--dry-run] [--yes] [--download-only]`

Syncs once, now. Waits for a pass of the background sync to end first.

- `--dry-run`: says what a sync would do and does nothing (no file, no state, nothing sent). It
  still reads Keep.
- `--yes`: goes ahead with a sync that trashes many notes at once, and sends emptied or cut-off
  files.
- `--download-only`: brings Keep's changes into the folder and sends nothing to Keep. What would
  be sent is listed under `pending`, and is sent by the next sync without the flag. A conflict
  still sets the file aside as a conflicted copy.
- Each sync leaves an empty `.nosync` file in the folder: Omacloud leaves a folder holding one
  alone, so the notes, which Google has, are not synced a second time. Not with `--dry-run`.

```json
{
  "folder": "/home/me/Documents/Keep",
  "dry_run": false,
  "download_only": false,
  "notes": 42,
  "changes": [
    {"action": "download", "path": "Plan for May.md"},
    {"action": "move", "path": "Shopping.md", "to": "Archive/Shopping.md"},
    {"action": "upload", "path": "Trip.md"}
  ],
  "pending": [{"action": "create", "path": "New.md", "reason": "this sync only downloads"}],
  "held": [{"action": "upload", "path": "Diary.md", "reason": "the file was emptied"}],
  "problems": [{"path": "Old.md", "message": "Keep did not take the edit; it will be sent again"}],
  "not_synced": [{"path": "photo.jpg", "reason": "not a .md file"}],
  "warnings": []
}
```

- `changes`: what was done (with `--dry-run`: what would be), each with a `path` under the folder.
  `action` is one of:
  - `download`: the file was written from Keep (new or changed).
  - `move`: the file was renamed or moved to `to` (the note was retitled or archived in Keep).
  - `remove`: the file was removed (the note was trashed in Keep).
  - `conflict`: the file was set aside as the conflicted copy `to`.
  - `upload`: the file's edit, new name or new folder was sent to its note.
  - `create`: a note was made from the file.
  - `trash`: the note was moved to Keep's trash (its file was removed).
- `pending`: changes in the folder not sent this time, `{"action","path","reason"}` with `action`
  one of `upload`, `create`, `trash` (or `download` for a file that changed during the sync). The
  reason is `--download-only`, or a file still being written (the background sync only). The next
  sync takes them up. They do not make the exit status 1.
- `held`: changes not sent because they look like a mistake (an emptied or cut-off file, a file
  as like two notes as either) or cannot be made from a file. They stay held until the file is put
  right or, for emptied and cut-off files, `sync --yes`. **Exit 1.**
- `problems`: changes that failed (a file that could not be written, a change Keep did not take).
  They are tried again by the next sync. **Exit 1.**
- `not_synced`: what is in the folder that is not a note's file, and why.
- `warnings`: things worth reading that stopped nothing.
- `notes`: notes in step with a file after the sync.

`--ids-only` prints one line per change (`<action> <path>`, with ` -> <to>` for `move` and
`conflict`); `--count` prints the number of changes.

### `google-keep start`

Turns the background sync on, now and at every login (`systemctl --user enable --now
google-keep.service`). It syncs `~/Documents/Keep` every two minutes; `--dir` does not apply.

```json
{"sync": "on", "folder": "/home/me/Documents/Keep"}
```

### `google-keep stop`

Turns the background sync off. The folder and its files stay.

```json
{"sync": "off", "folder": "/home/me/Documents/Keep"}
```

### Error codes

| `code` | Meaning |
| --- | --- |
| `usage` | Bad arguments, or `--dir` with `start`/`stop`. |
| `sign_in_required` | Not signed in to Google: run `google-session sign-in`. |
| `session_rejected` | Google ended the sign-in, or Keep refused a new access token: sign in again. |
| `keyring_unavailable` | The keyring (Secret Service) could not be read: unlock it. |
| `offline` | Google could not be reached. |
| `http` | Keep answered with an HTTP error (the status and Keep's message are in `message`). |
| `bad_response` | Keep's answer did not read as expected. Nothing was guessed. |
| `too_many_deletions` | The sync would trash most of the notes. Nothing was done. See `sync --dry-run`, then `sync --yes`. |
| `folder_missing` | The folder is gone while notes were in step with it. Put it back; nothing is trashed meanwhile. |
| `other_account` | The state is of another Google account. Sign in to that one, or use `--dir DIR --state-dir DIR`. |
| `other_folder` | The state is of another folder. Use `--state-dir DIR` for this one. |
| `io` | A file or the state could not be read or written (a damaged state file is named, never reset). |
| `error` | `systemctl` could not turn the background sync on or off. |

Exit codes: 0 on success; 1 on any failure, on a sync with `held` or `problems` entries, and for
`status` while signed out.

### Environment

- `GOOGLE_KEEP_API_URL`: another server for the `changes` call (the tests' stand-in).
- `GOOGLE_SESSION_TEST_SECRET_FILE`, `GOOGLE_SESSION_AUTH_URL`: `google-session`'s, for the tests.

## Code

- `src/api.rs`: the `changes` call: `targetVersion`/`toVersion`, the `truncated` loop, one retry on
  401, `forceFullResync`.
- `src/node.rs`: Keep's nodes as raw JSON: reading notes and checklists out of them, and the
  patches an edit, a new note and a trash send.
- `src/markdown.rs`: a note's content as a file and back; matching lines to items.
- `src/plan.rs`: the sync rules, pure (base, Keep's notes, the folder's files in; a plan out).
  Read its header before changing what a file may delete.
- `src/engine.rs`: one sync: the fetch, the folder scan, the plan applied, the state file.
- `src/cli.rs`: the command. `data/google-keep.service`: the systemd user unit (`google-keep run`).
- `tests/fake/`: a stand-in Keep over made-up notes. `tests/cli.rs`: the command against it.
