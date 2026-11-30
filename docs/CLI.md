# The command lines

`google-session` (the shared sign-in), `google-keep` and `google-photos`. For the rest of a Google
account (Gmail, Calendar, Contacts, Drive, Docs, Tasks) see
[OTHER-GOOGLE-APPS.md](OTHER-GOOGLE-APPS.md).

## The contract

The same one every iCloud tool follows.

- On a terminal the output is text. Piped, or with `--json`, it is the envelope
  `{"ok":true,"data":…,"summary":"…","meta"?:…}`. `--quiet` prints only `data`, `--ids-only` one id
  per line, `--count` a number, `--styled` forces text.
- Every command exits 0 on success and 1 on any failure. A failure prints nothing on stdout: the
  error `{"ok":false,"error":{"code","message","hint"?}}` is the last line of stderr (text mode:
  `error:` and `hint:` lines). Tell failures apart by `code`, never by the exit number.
- A result on stdout with exit 1 is a partial failure (a batch in which some items failed, a sync
  that held something back) or `status` while signed out.
- Nothing asks a question unless a person is at a terminal. A command that removes something
  needs `--yes` anywhere else.

Codes every tool shares:

| Code | Meaning | What to do |
|---|---|---|
| `usage` | bad arguments, or a removal without `--yes` | fix the call |
| `sign_in_required` | nobody is signed in | a person runs `google-session sign-in` |
| `session_rejected` | Google ended the sign-in | a person runs `google-session sign-in` |
| `keyring_unavailable` | the Secret Service keyring is locked or missing | unlock it |
| `offline` | Google cannot be reached | check the network, try again |
| `http`, `bad_response` | Google answered with an error or something unreadable | try again later |
| `io` | a file could not be read or written | see `message` |

## google-session

One sign-in for both tools. It is the sign-in an Android phone makes: the token it yields acts as
a phone signed in to the whole Google account, and is kept in the keyring (Secret Service) and
nowhere else. Only a person can sign in; never ask for a Google password in a chat.

### `google-session status [--check]`

Who is signed in. Reads no network unless `--check`, which asks Google for a Keep and a Photos
token. Exits 1 when signed out or rejected, and still prints the status.

```json
{"signed_in": true, "email": "me@example.com", "working": {"keep": true, "photos": true}}
```

`working` is there only with `--check`. Signed out: `{"signed_in": false}`.

When Google has refused the stored sign-in (any tool got `session_rejected`), a plain `status`
says so from then on, still without the network: `{"signed_in": true, "email": "…",
"rejected": true}` and exit 1. A new sign-in, a sign-out, or Google accepting the token again
clears it.

### `google-session sign-in [--timeout MINUTES]`

Opens Google's sign-in page in a private window of a Chromium-family browser, waits for a person
to sign in (30 minutes unless `--timeout`), and stores the account in the keyring. Fails with
`sign_in_failed` when the window is closed, the time runs out, no browser is installed, or the
browser breaks a rule below; with `offline` when Google's page does not load.

```json
{"signed_in": true, "email": "me@example.com"}
```

#### The sign-in window

The browser is the first of `chromium`, `google-chrome-stable`, `brave`, `brave-origin`,
`microsoft-edge-stable` on `PATH`, or the one `GOOGLE_SESSION_BROWSER` names
(`session/src/signin/browser.rs`; the design is icloud-for-omarchy's sign-in window). While the
window is open the browser holds a Google web session, so it is held to this:

- **A browser of its own.** Its profile is a new, empty, mode-700 directory,
  `$XDG_RUNTIME_DIR/google-session-signin-<pid>-<n>/`, never the owner's profile, and its window is
  a private (incognito) one: the browser keeps a private window's cookies in memory and writes
  none of them, and runs no extension in it. A browser that opens an ordinary window instead is
  not signed in with. The directory is removed when the window ends; one a killed `google-session`
  left is removed by the next sign-in, and by the end of the login session.
- **No port.** The DevTools protocol runs on a pair of pipes only `google-session` holds
  (`--remote-debugging-pipe`), so no other program on the computer can attach and read the
  session. The owner's flags file (`chrome-flags.conf`, `chromium-flags.conf`, ...) is not read,
  since it may name a debugging port and extensions to load: the launcher is given an empty
  configuration directory and none of the variables it takes flags from. A debugging port named
  before the window's own arguments is taken back, and a browser that listens on a TCP port all
  the same is not signed in with (checked before Google's page loads and before each read of the
  cookies).
- **Nothing secret in an argument, a file or the log.** The page is loaded and the cookie read
  over the pipe; the token goes from there to Google's sign-in endpoint and the keyring.
- **It ends with `google-session`.** The browser is asked to close, then its pipes are closed,
  which ends it; a `google-session` that is killed takes the browser with it the same way.

One thing differs from the iCloud window. A browser on the protocol's pipe sets
`navigator.webdriver` in its pages, which the browser on a port (the window before 2026-11-30)
did not, and Google is known to refuse browsers that set it. The window is started with
`--disable-blink-features=AutomationControlled`, so the page sees what it saw before; nothing
types into or reads the page. Chrome may show a bar about an unsupported flag for it.

**Not yet tried: a real Google sign-in.** The tests (`session/tests/signin.rs`, run by
`bin/check --browser`) drive the installed browser, drawing no window, against a stand-in for
Google's page on loopback. They prove the mechanism: the token read from a private window, no
listening port, a launcher's port taken back, a listening browser and an ordinary window
refused, the owner's flags file and variables not read through the browser's real launcher,
nothing of the session in a file, and no browser or profile left after a sign-in, a timeout or a
kill. They cannot prove that Google's own page works in a private window on the pipe, or that
Google accepts the sign-in at all (see the README's State), and nothing closed a visible window
by hand. Tested with Google Chrome only: it no longer takes `--load-extension`, so that an
extension loaded that way stays out of the page is shown only for Chromium, by the same test,
when it is run there.

### `google-session sign-out`

Forgets the account and the cached access tokens on this computer.
`{"signed_in": false, "was_signed_in": true}`. The made-up phone stays listed at
<https://myaccount.google.com/device-activity> until it is removed there.

### `google-session skill`

Prints the agent skill (`docs/skills/google/SKILL.md`).

### google-session environment

`GOOGLE_SESSION_BROWSER` names the browser for the sign-in window, as a command or a path
(default: the first Chromium-family browser on `PATH`, see [above](#the-sign-in-window)). For the
tests only: `GOOGLE_SESSION_TEST_SECRET_FILE` (a JSON file in place of the keyring) and
`GOOGLE_SESSION_AUTH_URL` (a stand-in for Google's sign-in endpoint).

## google-keep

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

### google-keep error codes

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

### google-keep environment

- `GOOGLE_KEEP_API_URL`: another server for the `changes` call (the tests' stand-in).
- `GOOGLE_SESSION_TEST_SECRET_FILE`, `GOOGLE_SESSION_AUTH_URL`: `google-session`'s, for the tests.

## google-photos

```
google-photos [--data-dir DIR] [--dir DIR] <command> [--json|--styled|--quiet|--ids-only|--count]
```

Output follows the contract shared with every iCloud and Google tool: text on a terminal, the
envelope `{"ok":true,"data":…,"summary":"…"}` when piped or with `--json`; `--quiet` prints only
`data`, `--ids-only` one id per line, `--count` the number of results. A failure prints nothing on
stdout: it is `{"ok":false,"error":{"code","message","hint"?}}` on one line of stderr (text mode:
`error:` and `hint:` lines), and the exit code is 1. Exit 0 otherwise. A batch (`download`,
`upload`, `trash`) in which some items failed prints its data, each failed item carrying `error`
and `code`, and exits 1; so does `status` while signed out.

An item's id is Google's media key.

Global flags:

- `--data-dir DIR`: catalog in `DIR/data`, settings in `DIR/config`, originals in `DIR/library`,
  instead of the XDG directories and `~/Pictures`.
- `--dir DIR`: for this run, save and look for originals under `DIR` instead of the library folder.
  The catalog then records the file in `DIR`; a later run without the flag looks in the library
  folder again.

### `google-photos status`

Sign-in state, where things live, catalog counts, the last sync. Reads no network. Exits 1 when
signed out.

```json
{"signed_in": true, "sign_in_error": null,
 "catalog": "/home/me/.local/share/google-photos/catalog.db", "catalog_exists": true,
 "items": 38, "photos": 36, "videos": 2, "trashed": 56, "bytes": 607265141, "downloaded": 4,
 "last_sync": "2026-11-23T16:40:00Z", "last_sync_unix": 1795452000,
 "incremental_sync_ready": true,
 "library_dir": "/home/me/Pictures",
 "settings": "/home/me/.config/google-photos/settings.json", "download_mode": "on_demand"}
```

`signed_in` is null with `sign_in_error` set when the keyring cannot be read. `items`, `photos`,
`videos`, `bytes` and `downloaded` leave the trash out; `trashed` counts it.

### `google-photos sync [--full] [--no-download]`

Brings the catalog up to date. `--full` lists the whole library again (catalog rows it does not
see are dropped; saved paths are kept). With the preference `download = all` it then downloads
every original that is not in the library folder, unless `--no-download`.

```json
{"mode": "full", "items": 38, "removed": 0, "pages": 2, "skipped": 0}
```

- `mode`: `full` (the whole library was listed) or `incremental`.
- `items`: items added or updated that are in the library. `removed`: items that left it (gone at
  Google, or moved to its trash).
- `pages`: answers fetched. `skipped`: listing entries that could not be read as an item.
- With `download = all`: also `downloaded` and `download_failed` (counts); exit 1 if any failed.

A sync that is stopped goes on where it stopped the next time.

### `google-photos list [filters]`

Items in the catalog, newest first. `--ids-only` and `--count` apply.

- `--since DATE`, `--until DATE`: taken at or after / before `DATE` (`YYYY-MM-DD`,
  `YYYY-MM-DDTHH:MM[:SS][Z]`, both UTC, or Unix seconds).
- `--kind photo|video`, `--favorites`, `--archived` (only archived ones; archived items are
  otherwise listed with the rest).
- `--trashed`: the items in Google's trash instead of the library.
- `--text TEXT`: in the file name or the place, any letter case.
- `--limit N`.

```json
[{"id": "AF1Qip…", "filename": "IMG_0001.HEIC", "created": "2023-11-14T22:13:20Z",
  "created_unix": 1700000000, "kind": "photo", "size": 2345678, "width": 4032, "height": 3024,
  "favorite": false, "archived": false, "trashed": false, "place": null,
  "local_path": "/home/me/Pictures/2023/11/IMG_0001.HEIC"}]
```

`local_path` is null when the original is not on disk (never downloaded, or deleted). Text mode
prints tab-separated `id, created, kind, size, filename, local_path or -`.

### `google-photos info ID`

One item, with everything `list` gives plus:

```json
{"sha1": "0a4d55a8d778e5022fab701977c5d840bbc486d0", "timezone_offset": 7200,
 "uploaded": "2023-11-14T22:14:20Z", "trashed_at": null, "duration_ms": null,
 "latitude": null, "longitude": null,
 "camera": {"make": "…", "model": "…", "aperture": 1.8, "shutter_speed": 0.01, "iso": 50,
            "focal_length": 4.2},
 "original_quality": true, "edited": false, "motion_photo": false, "origin": "self"}
```

`timezone_offset` is seconds east of UTC. `origin` is `self`, `partner` or `shared`.

### `google-photos download ID… | --all [--trashed]`

Originals into the library folder, one after another. `--all` is every item of the library whose
original is not in the folder (never downloaded, or its file gone); run again after being
interrupted, it goes on with what is still missing. `--trashed` allows ids of items in the trash.

```json
[{"id": "AF1Qip…", "path": "/home/me/Pictures/2023/11/IMG_0001.HEIC", "downloaded": true},
 {"id": "AF1Qiq…", "path": "/home/me/Pictures/2023/11/IMG_0002.HEIC", "downloaded": false},
 {"id": "AF1Qir…", "error": "the download of … does not match Google's checksum (…)",
  "code": "checksum_mismatch"}]
```

One entry per id asked for, in that order. `downloaded` is false when the file was already in the
folder. `--ids-only` prints the ids that succeeded. Text mode prints each path as it finishes and
failures on stderr. An id not in the catalog (`not_found`) or in the trash without `--trashed`
(`in_trash`) fails the command before anything is fetched. Per-item `code` is one of
`checksum_mismatch`, `http`, `offline`, `io`, `error`.

### `google-photos upload FILE… [--no-sync]`

**Never run against Google; see above.** Uploads each file at original quality unless Google
already has the same bytes, then syncs so the new items are in the catalog. The local file is not
moved, and the catalog does not record it as the item's download.

```json
{"files": [{"file": "/tmp/a.jpg", "id": "AF1Qip…", "duplicate": false},
           {"file": "/tmp/b.jpg", "id": "AF1Qiq…", "duplicate": true},
           {"file": "/tmp/c.jpg", "error": "…", "code": "io"}],
 "uploaded": 1, "duplicates": 1, "failed": 1,
 "sync": {"mode": "incremental", "items": 1, "removed": 0, "pages": 1, "skipped": 0},
 "sync_error": null}
```

Exits 1 if a file failed or the sync afterwards did. `--ids-only` prints the ids.

### `google-photos trash ID… --yes`

**Never run against Google; see above.** Moves items to Google's trash, on every device, then
syncs. Asks first on a terminal; anywhere else `--yes` is required (`usage` otherwise). Files
already downloaded stay. The call names an item by the SHA-1 of its bytes, so a second item with
the same bytes may go to the trash with it.

```json
[{"id": "AF1Qip…", "trashed": true, "already": false},
 {"id": "AF1Qiq…", "trashed": true, "already": true}]
```

`already` is true for an item that was in the trash before. The call is all or nothing: when it
fails, every item not already in the trash carries `error` and `code`, and the exit code is 1.

### `google-photos config [--library-dir DIR] [--download on-demand|all]`

Shows the preferences, or changes and saves them (`~/.config/google-photos/settings.json`).

```json
{"library_dir": "/home/me/Pictures", "download": "on_demand",
 "file": "/home/me/.config/google-photos/settings.json", "saved": false}
```

`download` is `on_demand` (the default: originals download when `download` names them) or `all`
(every `sync` also downloads what is not in the folder).

### google-photos error codes

| code | when |
|---|---|
| `usage` | bad arguments; `trash` without `--yes` where nobody can be asked |
| `not_found` | no such item in the catalog; a reading command before the first `sync` |
| `in_trash` | `download` of an item in Google's trash without `--trashed` |
| `sign_in_required` | not signed in: run `google-session sign-in` |
| `session_rejected` | Google ended the sign-in, or refused a fresh access token: sign in again |
| `keyring_unavailable` | the keyring cannot be read |
| `offline` | Google cannot be reached |
| `http` | Google answered an error status (a 5xx carries a "try again later" hint; a 400, 404 or 410 during `sync` suggests `sync --full`) |
| `bad_response` | an answer that does not read |
| `checksum_mismatch` | per item: the download is not the file Google lists |
| `io` | a file or folder could not be read or written |
| `error` | anything else, the catalog included |
