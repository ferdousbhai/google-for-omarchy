# google-photos

Lists a personal Google Photos library and downloads its originals into the Pictures folder. A
Rust library and a command line; no window, no background service.

Google's public Photos API has only read what an app uploaded itself since 2025, so this speaks
as the Google Photos phone app does, with the sign-in `google-session` holds. The protocol
reference is [gpmc](https://github.com/xob0t/gpmc) 0.9.0 (MIT). Google can change it without
notice.

## What it does

- `sync` keeps a catalog of the library (SQLite, `~/.local/share/google-photos/catalog.db`). The
  first sync lists everything; later ones ask only for what changed. An item moved to Google's
  trash stays in the catalog, marked, and is left out of listings and downloads unless asked for;
  an item Google reports as gone leaves the catalog.
- `list` and `info` read the catalog only, so they work offline.
- `download` fetches originals on demand. Each download is checked against the size and the SHA-1
  Google lists for the file; one that does not match is discarded and reported.
- `upload` and `trash` change the library. They are built from gpmc and tested against a stand-in
  server only: **they have never been run against Google.** `trash` moves items to Google's trash;
  nothing here deletes for good.

Nothing watches the Pictures folder, nothing is uploaded from it unless a file is named to
`upload`, and nothing is copied to or from iCloud.

## The Pictures folder

Originals go to `<library>/<year>/<month>/<file name>`, the library being the XDG Pictures folder
(`~/Pictures`) unless `config --library-dir` says otherwise. Year and month are those of the time
the photo was taken, in UTC, with no time zone applied: the rule iCloud Photos uses, so both tools
fill the same folders. An item with no time taken goes by the time Google received it.

**Coexisting with iCloud Photos.** The two share the folders and the naming, and neither replaces
a file:

- A name that is taken gets a number before the extension: `IMG_0001.HEIC`, `IMG_0001 (2).HEIC`,
  `IMG_0001 (3).HEIC`. This is iCloud Photos' numbering.
- A download is written to a hidden temporary file in the destination folder
  (`.google-photos-<random>.part`), checked, and moved to its name with a rename that fails rather
  than replace. A temporary file a killed download left behind is removed a day later, the next
  time something is downloaded into that folder.
- Before downloading, the folder is searched for the file. iCloud Photos takes a file with the
  item's name and exact size for its own download. Google lists the SHA-1 of every original, so
  here such a file is also hashed: if the hash agrees it is the item's (the catalog records it,
  nothing is downloaded); if not, it is someone else's and the download takes the next number. A
  file of the right size under any other name in that month's folder is hashed too. So the same
  photo downloaded by iCloud Photos is found instead of fetched twice, and iCloud Photos, by its
  own rule, finds a photo this tool downloaded.
- Two items of the library with the same bytes (Google lists such pairs) share one file.
- For an item Google lists without a SHA-1, name and exact size decide, as in iCloud Photos, unless
  the catalog has that file as another item's.

**Omacloud.** Unlike Keep, Photos puts no `.nosync` file in its folders: they are the Pictures
folder, shared with iCloud Photos and with pictures that are in no cloud, so Omacloud syncs them
like any other.

**Deleting a local file** deletes nothing at Google and nothing in the catalog: the item is still
listed, with `local_path` null. Nothing brings the file back uninvited. It is downloaded again
when `download <id>` names it, by `download --all`, or after a `sync` when the preference
`download` is `all` (that preference means "keep every original in the folder"). This is what
iCloud Photos does.

**Items in Google's trash** keep their downloaded file. `download --all` never fetches them;
`download --trashed <id>` does.

## Command line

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

### status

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

### sync [--full] [--no-download]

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

### list [filters]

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

### info ID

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

### download ID… | --all [--trashed]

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

### upload FILE… [--no-sync]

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

### trash ID… --yes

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

### config [--library-dir DIR] [--download on-demand|all]

Shows the preferences, or changes and saves them (`~/.config/google-photos/settings.json`).

```json
{"library_dir": "/home/me/Pictures", "download": "on_demand",
 "file": "/home/me/.config/google-photos/settings.json", "saved": false}
```

`download` is `on_demand` (the default: originals download when `download` names them) or `all`
(every `sync` also downloads what is not in the folder).

### Error codes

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

## For the tests

`GOOGLE_PHOTOS_API_URL` replaces `https://photosdata-pa.googleapis.com` (the listing and the other
app calls), `GOOGLE_PHOTOS_DOWNLOAD_URL` the scheme and host of every item link, and
`GOOGLE_PHOTOS_UPLOAD_URL` `https://photos.googleapis.com`. With `GOOGLE_SESSION_TEST_SECRET_FILE`
and `GOOGLE_SESSION_AUTH_URL` (google-session's) nothing reaches Google or the keyring.
`tests/support` is the stand-in server; `tests/cli.rs` runs the built binary against it.

Without those variables an access token is only ever sent to Google's API hosts and, for a
download, to an `https://*.googleusercontent.com` link.

## Code

- `proto.rs`: the protobuf wire format, read and written without a schema.
- `api.rs`: the HTTP calls. The three listing requests are gpmc's request bodies, byte for byte
  (`src/requests/*.bin`, with the tokens put in); a test compares them with what gpmc produces.
- `library.rs`: one answer of the listing read into items; the field numbers are gpmc's.
- `catalog.rs`: the SQLite catalog. `sync.rs`: the order of the calls and the tokens.
- `download.rs`: where an original goes and how a file already there is recognised.
- `write.rs`: upload and trash. `config.rs`: directories and preferences. `cli.rs`: the commands.
