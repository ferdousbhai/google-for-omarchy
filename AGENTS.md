# google-for-omarchy

Google Keep and Google Photos for Omarchy/Arch, on one Google sign-in held in the keyring. Each is
a library and a scriptable `--json` command line; there are no windows yet. The rest of Google
(Gmail, Calendar, Contacts, Drive, Docs, Tasks) is not built here: `docs/OTHER-GOOGLE-APPS.md` says
what to use for each.

This file is for working on the code. For *using* the command lines as an agent, read
`docs/CLI.md`; `docs/skills/google/SKILL.md` is the installable skill, embedded in
`google-session skill`.

The model for everything here is the sibling repository
[icloud-for-omarchy](https://github.com/ferdousbhai/icloud-for-omarchy): same layout, same command
line contract, same folders. When a question of convention comes up, do what it does.

## Code index

Cargo workspace (`Cargo.toml`):

- `session/` — `google-session`: the library every tool links and the `google-session` command.
  `signin/` shows Google's device-setup page in a private window of the owner's Chromium-family
  browser (`browser.rs`: a profile of its own, deleted afterwards; the DevTools protocol on pipes,
  never a port; the owner's flags file and extensions kept out) and reads the `oauth_token`
  cookie; the rules it is held to are in `docs/CLI.md`. `auth.rs` exchanges
  it for the master token, and the master token for an access token per app; `secrets.rs` keeps
  the account in the Secret Service through `secret-tool`. There is no daemon: the master token
  does not rotate.
- `keep/` — `google-keep`: Keep notes as Markdown files in `~/Documents/Keep`, synced both ways.
  See `keep/README.md`.
- `photos/` — `google-photos`: the Photos library's catalog, and originals downloaded into
  `~/Pictures/<year>/<month>/`, the folders iCloud Photos downloads into. See `photos/README.md`.
- `docs/` — `CLI.md` (every command, JSON shape and error code), `skills/google/SKILL.md`,
  `OTHER-GOOGLE-APPS.md`.
- `bin/check` — rustfmt, clippy `-D warnings`, all tests; with `--changed`, only what a change can
  affect, by the table of paths at its top.
- `.githooks/pre-push` — runs `bin/check` before a push; the same file in every product repository.
  `.github/workflows/check.yml` — runs it on GitHub.

`icloud-session` and `icloud-app` are linked from icloud-for-omarchy by git `rev` for the command
line contract (`icloud_session::output`) and an app's data directory, lock and JSON files
(`icloud_app::store`). Nothing here talks to iCloud.

## Commands

```sh
bin/check                      # rustfmt, clippy -D warnings, every test
bin/check --browser            # also the sign-in window's tests, in the installed browser, unseen
bin/check --changed [BASE]     # what differs from BASE (default: origin's main) decides what runs
bin/check --changed --list     # say what would run, and why, and run nothing
cargo test -p google-keep      # one crate
cargo fmt --all                # max_width = 120 (rustfmt.toml)
git config core.hooksPath .githooks   # once per clone: bin/check before every push (NO_CHECK=1 skips it)
```

`--changed` skips clippy and the tests when only prose changed (the READMEs, `docs/`, this file),
and says so; anything else runs them all, since the three crates are one unit and their tests take
seconds. `docs/skills/google/SKILL.md` counts as code: it is compiled into `google-session`. A path
the table in `bin/check` does not know, a base it cannot find, or `CHECK_ALL=1` runs everything. A
file that some crate compiles in or reads in its tests gets a line in that table (the selector's
test, part of every run, fails on an `include_str!` the table calls prose). A release is cut only
from a commit that plain `bin/check` has passed.

The hook checks a push of the checked-out branch by what it changed since the commit the remote has
(`bin/check --changed <that commit>`), and a new branch or several at once in full. GitHub runs
`.github/workflows/check.yml` in an Arch container: a push to `main` by what it changed, and only
when the commit before it passed its own run; everything for a pull request, another branch, a tag,
a run started by hand, and `main` every night. The run's summary says what ran and what was
skipped. Neither runs `--browser`: the sign-in window's tests stay with whoever changes
`session/src/signin`.

Build deps: rust, sqlite. Run deps: libsecret (`secret-tool`), and for the sign-in window a
Chromium-family browser (chromium, google-chrome-stable, brave, brave-origin or
microsoft-edge-stable; the same list and order as icloud-for-omarchy's sign-in window).

## Rules

- **Unofficial protocols.** Keep and Photos speak as Google's phone apps do, because Google has no
  public API for either on a personal account. The references are
  [gkeepapi](https://github.com/kiwiz/gkeepapi), [gpmc](https://github.com/xob0t/gpmc) and
  [gpsoauth](https://github.com/simon-weber/gpsoauth). Google can change these without notice:
  a field this code does not know must be kept, never dropped, and a response that does not read
  is an error naming it, never a guess.
- **The master token acts as a phone signed in to the whole Google account.** It lives in the
  keyring and nowhere else: not in a file, an argument, an environment variable, a log, a test
  fixture or this repository. Access tokens last an hour and stay under
  `$XDG_RUNTIME_DIR/google-session/`, mode 600.
- **Tests never touch a real account or the real keyring.** `GOOGLE_SESSION_TEST_SECRET_FILE`
  swaps the keyring for a JSON file, `GOOGLE_SESSION_AUTH_URL` the sign-in endpoint for a stand-in,
  and each tool has its own variable for Google's API. Fixtures are made up: no real note, file
  name, media key or address.
- **Nothing is written to a real Google account while trying code out** unless the owner has said
  so for that change. Try sync code against the stand-in servers and scratch folders, never
  `~/Documents` or `~/Pictures`.
- **Notes are never read-only**, and stay plain Markdown with no ids in them.
- **No mirroring between clouds.** Google Photos and iCloud Photos download into the same folders;
  neither uploads what the other downloaded, and nothing watches the folder.
- **No AI in the apps.** A command line and a skill; any agent on the computer uses them.
- **No Python, no Playwright** in what ships or in the tests.
- Command line contract, shared with every iCloud tool (`icloud_session::output`): text on a
  terminal, the envelope `{"ok":true,"data","summary","meta"?}` when piped or with `--json`;
  `--quiet`, `--ids-only`, `--count`. A failure is `{"ok":false,"error":{"code","message",
  "hint"?}}` on one line of stderr and exit 1; the stable `code` tells failures apart. New commands
  follow this and are added to `docs/CLI.md` and the skill.
- Commit finished work to `main` and push; commit named paths, never `git commit -a`. A release
  (tag, package, website) needs the owner's explicit go.
