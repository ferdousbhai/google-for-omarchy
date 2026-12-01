# Google for Omarchy

Google Keep and Google Photos for [Omarchy](https://omarchy.org) (and any Arch Linux), on one
Google sign-in, in the folders [iCloud for Omarchy](https://github.com/ferdousbhai/icloud-for-omarchy)
uses, so a person with an iPhone, an Android phone or both has one home for their data.

- **Keep**: your notes as Markdown files in `~/Documents/Keep`, synced both ways. Edit, add,
  rename or delete them with any editor, and Keep follows. Checklists are Markdown checkboxes.
- **Photos**: your Google Photos library listed and searchable from the command line, with
  originals downloaded on demand into `~/Pictures/<year>/<month>/`, the folders iCloud Photos
  downloads into. A photo that is already there is found, not fetched twice.
- **Everything else in a Google account** (Gmail, Calendar, Contacts, Drive, Docs, Sheets, Tasks)
  already has a working route on Omarchy and is not rebuilt here:
  [docs/OTHER-GOOGLE-APPS.md](docs/OTHER-GOOGLE-APPS.md) says which tool to use for each and how
  to set it up.

There are no windows yet: each tool is a command line with JSON output, for scripts and AI
agents, and the data is files in your home folder.

| Directory | Command | What it is |
|---|---|---|
| [session/](session/) | `google-session` | The shared sign-in: a sign-in window, the keyring, and the library both tools link. |
| [keep/](keep/README.md) | `google-keep` | Keep notes as Markdown files, synced both ways; a background sync that `google-keep start` turns on. |
| [photos/](photos/README.md) | `google-photos` | The Photos library's catalog, search, and downloads of originals. |

Every command and its JSON: [docs/CLI.md](docs/CLI.md). The agent skill:
[docs/skills/google/SKILL.md](docs/skills/google/SKILL.md), printed by `google-session skill`.

## How it reaches Google

Google has no public API for a personal account's Keep notes, and since March 2025 its Photos API
only reads what an app uploaded itself. So both tools speak as Google's own phone apps do, the way
[gkeepapi](https://github.com/kiwiz/gkeepapi) and [gpmc](https://github.com/xob0t/gpmc) do. That
has consequences worth knowing before signing in:

- **The sign-in is a phone's.** `google-session sign-in` opens Google's own sign-in page; what it
  yields acts as an Android phone signed in to your whole Google account. It is kept in the
  keyring (Secret Service) and nowhere else. `google-session sign-out` forgets it here; removing
  the device at <https://myaccount.google.com/device-activity> ends it at Google.
- **It is unofficial.** Google can change these protocols without notice, and using them may be
  against Google's terms of service. Nothing here hides what it is.
- **Nothing is mirrored.** Google Photos and iCloud Photos share folders, but neither uploads what
  the other downloaded, and nothing watches the folder.

## State

Version 0.1.0 is the source alone: no package, no installer; build it as [Building](#building) says. Tried on one real account on 2026-11-23:

| | Works on a real account | Only tested against a stand-in server |
|---|---|---|
| Sign-in | the token exchange; access tokens for Keep and Photos | the sign-in window end to end (tested in the installed browser, unseen, against a stand-in for Google's page) |
| Keep | downloading text notes, archived ones included; a second sync changing nothing | everything that writes to Keep; checklists in both directions |
| Photos | listing, changes-only listing, downloading photo and video originals, each checked against Google's SHA-1 | `upload`, `trash`; a library large enough to page; `download --all` |

**The sign-in did not last.** On 2026-11-24, a day after that sign-in, Google refused its token
for both apps (`BadAuthentication`), and refused a new sign-in in the window with "You're trying
to sign in on a device Google doesn't recognize". Whether the account's owner or Google ended
the first one is not known. Until a sign-in is seen to last, treat this method as unreliable; a
sign-in from a browser profile Google already knows has not been tried.

What the projects this follows say about it (read on 2026-12-01): the sign-in here is already
[gpsoauth](https://github.com/simon-weber/gpsoauth)'s documented "alternative flow", so they offer
nothing further to try. They expect such a sign-in to last until Google ends it, and none of them
says when Google does: gpsoauth's author guesses the token is "like refresh tokens, which don't
expire but might be revoked" ([issue 40](https://github.com/simon-weber/gpsoauth/issues/40)), and
[gkeepapi](https://gkeepapi.readthedocs.io/en/latest/) says `BadAuthentication` "usually occurs
when Google thinks the login request looks suspicious". Their users report the same as here: a
sign-in refused later, sometimes with a security alert from Google
([gkeepapi 189](https://github.com/kiwiz/gkeepapi/issues/189),
[171](https://github.com/kiwiz/gkeepapi/issues/171)), with no fix on record. An app password no
longer helps (gkeepapi took that advice out of its docs in 2025). So: a sign-in may end at any
time, signing in again may be refused, and Google may write to you about it.

**The sign-in window has not been tried on Google since it was rebuilt.** On 2026-11-30 it became
a private window spoken to over pipes instead of a debugging port
([what it is held to](docs/CLI.md#the-sign-in-window)). Its tests drive the installed browser
against a stand-in for Google's page; no real Google sign-in has gone through it. That is the
owner's to try.

Not built: windows, packages and an installer, and a `~/Documents/Tasks` folder. The hub that
shows these beside the iCloud apps is Ghost (`ferdousbhai/ghost`: its Connect page and sources).

## Building

```sh
bin/check                             # rustfmt, clippy, every test (none reaches Google)
bin/check --changed                   # only what the change since origin's main can affect
git config core.hooksPath .githooks   # once per clone: bin/check before every push
cargo build --release
```

GitHub runs the same check on every push and pull request, and on `main` every night
(`.github/workflows/check.yml`).

Build needs rust and sqlite. Running needs libsecret (`secret-tool`) and, for the sign-in window,
a Chromium-family browser: the first of `chromium`, `google-chrome-stable`, `brave`,
`brave-origin`, `microsoft-edge-stable` on `PATH`, or the one `GOOGLE_SESSION_BROWSER` names.

## License

MIT. What speaks to Google was written by reading gpsoauth, gkeepapi and gpmc; see
[NOTICE](NOTICE).
