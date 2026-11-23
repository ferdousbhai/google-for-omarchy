# The rest of Google on Omarchy

This repository builds only what nothing else provides: Google Keep and Google Photos, for which
Google has no public API on a personal account. Everything else in a Google account already has a
working route on Omarchy. This page says which, how to set each up, and what was checked.

| Google app | Use | A person gets | An agent gets |
|---|---|---|---|
| Gmail | [Cloudmail](https://github.com/ferdousbhai/cloud-mail) | the Cloudmail app | `cloudmail`, skill `cloudmail` |
| Calendar | [Cloud Calendar](https://github.com/ferdousbhai/cloud-calendar) | the Cloud Calendar app, event notifications | `cloud-calendar`, skill `cloud-calendar` |
| Contacts | [Cloud Contacts](https://github.com/ferdousbhai/cloud-contacts) | the Cloud Contacts app | `cloud-contacts`, skill `cloud-contacts` |
| Drive | `rclone` | the folder `~/Google Drive` | the same folder; `gws drive` for sharing and metadata |
| Docs, Sheets, Slides | `gws`, and exported copies through `rclone` | exported files in `~/Google Drive` | `gws docs`, `gws sheets`, `gws slides` |
| Tasks | `gws` | nothing on the desktop (use tasks.google.com) | `gws tasks` |
| Keep | `google-keep` (this repository) | Markdown files in `~/Documents/Keep` | the same files |
| Photos | `google-photos` (this repository) | originals in `~/Pictures/<year>/<month>/` | `google-photos` |

There are three separate Google sign-ins behind this, and they do not replace one another:

- **The Cloud apps'** ordinary Google sign-in, one per app, asked for when an account is added.
- **`gws`'s** ordinary Google sign-in, for Tasks, Docs, Sheets and Drive metadata.
- **`google-session`'s** phone-style sign-in, for Keep and Photos only.

## Gmail, Calendar, Contacts: the Cloud apps

Each brings its own Google sign-in; no Google Cloud project of your own is needed.

```sh
cloudmail account add gmail
cloud-calendar account add google
cloud-contacts account add google
```

Each opens Google's sign-in in the browser once. Google shows a "Google hasn't verified this app"
warning until its review of the Cloud apps' project finishes. Cloud Calendar needs `gws` installed
(`npm install -g @googleworkspace/cli`); it keeps that sign-in in its own directory, apart from any
`gws` you use yourself.

## Drive: a synced folder with rclone

`rclone` (in the Arch repositories, `omarchy pkg add rclone`) speaks the official Drive API and has
a two-way mode, `bisync`. No sync engine of ours is needed.

Set up, once:

```sh
rclone config create gdrive drive scope=drive      # opens Google's sign-in in the browser
mkdir -p ~/"Google Drive"
rclone bisync ~/"Google Drive" gdrive: --resync    # the first run only: makes both sides equal
```

Then each sync is:

```sh
rclone bisync ~/"Google Drive" gdrive: --conflict-resolve none --drive-export-formats docx,xlsx,pptx
```

To run it every few minutes, a systemd user timer:

```ini
# ~/.config/systemd/user/google-drive.service
[Unit]
Description=Sync ~/Google Drive with Google Drive
[Service]
Type=oneshot
ExecStart=/usr/bin/rclone bisync "%h/Google Drive" gdrive: --conflict-resolve none --drive-export-formats docx,xlsx,pptx --resilient --recover --max-lock 2m

# ~/.config/systemd/user/google-drive.timer
[Unit]
Description=Sync ~/Google Drive every five minutes
[Timer]
OnBootSec=2min
OnUnitInactiveSec=5min
[Install]
WantedBy=timers.target
```

```sh
systemctl --user enable --now google-drive.timer
```

What to know:

- **Use your own OAuth client.** rclone's shared Google client is being retired during 2026 and
  rclone warns on every run. Make a client as <https://rclone.org/drive/#making-your-own-client-id>
  describes and pass `client_id=… client_secret=…` to `rclone config create`.
- **Conflicts keep both files.** With `--conflict-resolve none`, a file changed on both sides
  becomes `name.conflict1` (this computer's) and `name.conflict2` (Drive's).
- **Deletions travel both ways.** A file deleted here goes to Drive's trash; one deleted in Drive
  is deleted here. `bisync` refuses a run that would delete more than half of either side unless
  given `--force`.
- **Google Docs, Sheets and Slides are not files.** `--drive-export-formats` brings them down as
  exported Office copies. Treat those as read-only copies: edit the document in Google, or through
  `gws`. To leave them out entirely, use `--drive-skip-gdocs`.
- To sync one folder of Drive instead of all of it, name it: `gdrive:Work`.

Checked on 2026-11-23 with rclone 1.76.0 against a scratch folder in a real Drive: the first
`--resync`, an edit made here reaching Drive, a file added in Drive arriving here, a deletion in
Drive removing the local file, and a both-sides edit kept as `.conflict1` and `.conflict2`. Not
checked: exported Google Docs, a large Drive, and the timer over days.

## Tasks, Docs, Sheets, Slides: gws

Google's own [Workspace CLI](https://github.com/googleworkspace/cli) covers these in full, as JSON,
and is meant for agents. It is a command line only: it writes no files.

```sh
npm install -g @googleworkspace/cli
gws auth setup          # once: a Google Cloud project and OAuth client of your own (needs gcloud)
gws auth login -s tasks,drive,docs,sheets,slides
```

```sh
gws tasks tasklists list
gws tasks tasks list --params '{"tasklist": "<list id>"}'
gws tasks tasks insert --params '{"tasklist": "<list id>"}' --json '{"title": "Buy milk", "due": "2026-12-01T00:00:00Z"}'
gws tasks tasks patch --params '{"tasklist": "<list id>", "task": "<task id>"}' --json '{"status": "completed"}'
gws docs documents get --params '{"documentId": "<id>"}'
gws sheets spreadsheets values get --params '{"spreadsheetId": "<id>", "range": "Sheet1!A1:D20"}'
gws schema tasks.tasks.insert      # any method's parameters and body
```

What to know:

- The Tasks API carries a title, notes, a due **day**, done or not, and position. It has no due
  time and no repeat rule, whatever the Google Tasks app shows.
- There is no Tasks folder. If tasks should be files beside `~/Documents/Reminders`, that is a
  small engine still to be written on this API (the design is `reminders/src/folder.rs` in
  icloud-for-omarchy).
- `gws keep` exists but is the Google Workspace (business) Keep API: it does not serve a personal
  account. `gws` has no Photos service.

Checked on 2026-11-23 with gws 0.22.5: the commands and their parameters, from `gws schema` and
`--help`. Not run against an account that day, because the `gws` sign-in on the test machine had
expired.
