//! The command line. Keep is a folder of Markdown files, so there is
//! nothing here for reading or writing notes: only `status`, a sync on
//! demand, and turning the background sync on and off. Output follows the
//! contract every product shares ([`icloud_session::output`]): text on a
//! terminal, the JSON envelope when piped; a failure is one JSON line on
//! stderr with a stable `code`, and exit 1.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use clap::{Parser, Subcommand};
use icloud_app::store;
use icloud_session::cli::EXIT_ERROR;
use icloud_session::output::{self, CliError, OutputFlags, Response};
use icloud_session::time::rfc3339;
use serde_json::json;

use crate::api::Client;
use crate::engine::{self, Engine, Options, Outcome, Problem, State};

const SERVICE: &str = "google-keep.service";
/// How long the background sync rests between passes.
const INTERVAL: Duration = Duration::from_secs(120);
/// The background sync leaves a file alone until it has been still this long.
const SETTLE: Duration = Duration::from_secs(10);
const LOCK: &str = "lock";

const AFTER_HELP: &str = "\
Google Keep is the folder ~/Documents/Keep: one Markdown file per note, read
and written with anything. This command only reports on the sync and turns it
on and off.

A file's name is its note's title; the file's text is the note's text. A
checklist is `- [ ]` / `- [x]` lines, indented under the item they belong to.
Archived notes are in Archive/. Edit a file and the note changes; a new .md
file is a new note; rename or move a file and the note is retitled or
(un)archived; remove a file and the note goes to Keep's trash. Colour, labels,
pin, reminders and attachments are not in the files and are never changed.

When a note and its file both changed, both are kept: the file is renamed
`name (conflicted copy <host> <date>).md` (and becomes a note of its own) and
Keep's version takes the name. An emptied or cut-off file is not sent, and
removing most of the folder at once is refused: `sync --dry-run` shows what a
sync would do, `sync --yes` goes ahead.

Output: text on a terminal, a JSON envelope {\"ok\":true,\"data\",\"summary\"}
when piped. --json forces the envelope, --styled text, --quiet prints only
the data, --ids-only one line per change a sync made, --count their number. A
failure prints nothing on stdout: it is
{\"ok\":false,\"error\":{\"code\",\"message\",\"hint\"?}} on one line of
stderr, or error:/hint: lines on stderr in text mode.

Exit codes: 0 ok; 1 any failure, a sync that held changes back or left some
for later, or status while signed out (the status is printed all the same).
The error's code says what failed:
  usage, too_many_deletions (see them with `google-keep sync --dry-run`, then
    `google-keep sync --yes`), folder_missing, other_account, other_folder
  sign_in_required, session_rejected, keyring_unavailable
  offline, http, bad_response, io, error";

#[derive(Parser)]
#[command(
    name = "google-keep",
    version,
    about = "Keeps ~/Documents/Keep in sync with Google Keep",
    after_help = AFTER_HELP
)]
struct Args {
    #[command(flatten)]
    out: OutputFlags,
    /// The local folder for `status` and `sync` (default: ~/Documents/Keep,
    /// the one the background sync keeps).
    #[arg(long, global = true, value_name = "DIR")]
    dir: Option<PathBuf>,
    /// Where the sync state is kept (default: ~/.local/share/google-keep).
    /// One state serves one folder.
    #[arg(long, global = true, value_name = "DIR", hide = true)]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Whether the sync is on, when it last ran, and what went wrong.
    Status,
    /// Sync once, now.
    Sync {
        /// Say what would be done, and do nothing.
        #[arg(long)]
        dry_run: bool,
        /// Go ahead with a sync that trashes many notes at once or sends an
        /// emptied file.
        #[arg(long)]
        yes: bool,
        /// Only bring Keep's changes into the folder: send nothing to Keep,
        /// and list what would be sent as pending.
        #[arg(long)]
        download_only: bool,
    },
    /// Turn the background sync on, now and at every login.
    Start,
    /// Turn the background sync off.
    Stop,
    /// Sync again and again (what the background service runs).
    #[command(hide = true)]
    Run,
}

struct Paths {
    folder: PathBuf,
    state_dir: PathBuf,
}

pub fn run() -> u8 {
    let args = match output::parse::<Args>() {
        Ok(args) => args,
        Err(code) => return code,
    };
    let mode = args.out.mode();
    // The service runs with no options, so it only ever keeps the default
    // folder: saying "on" for another one would be untrue.
    let own_folder = args.dir.is_some() || args.state_dir.is_some();
    let paths = Paths {
        folder: args.dir.unwrap_or_else(engine::default_folder),
        state_dir: args.state_dir.unwrap_or_else(engine::default_state_dir),
    };
    let result = match args.command {
        Cmd::Start | Cmd::Stop if own_folder => Err(CliError::new(
            "usage",
            EXIT_ERROR,
            "the background sync keeps ~/Documents/Keep only; --dir does not apply to start and stop",
        )
        .hint("sync another folder by hand: `google-keep --dir DIR --state-dir DIR sync`")),
        Cmd::Status => status(&paths),
        Cmd::Sync {
            dry_run,
            yes,
            download_only,
        } => sync_once(
            &paths,
            Options {
                dry_run,
                download_only,
                yes,
                settle: None,
            },
        ),
        Cmd::Start => service(&["enable", "--now", SERVICE], "on", &paths),
        Cmd::Stop => service(&["disable", "--now", SERVICE], "off", &paths),
        Cmd::Run => run_forever(&paths),
    };
    match result {
        Ok(response) => response.print(mode),
        Err(e) => e.report(mode),
    }
}

fn failure(e: &engine::Error) -> CliError {
    use engine::Error as E;
    match e {
        E::Session(e) => google_session::cli::failure(e),
        E::Io(_) => CliError::new("io", EXIT_ERROR, e.to_string()),
        E::FolderMissing(folder) => CliError::new("folder_missing", EXIT_ERROR, e.to_string()).hint(format!(
            "put {} back (mount its disk, or move it back); no note is trashed while it is missing",
            folder.display()
        )),
        E::TooManyDeletions { .. } => CliError::new("too_many_deletions", EXIT_ERROR, e.to_string())
            .hint("see them with `google-keep sync --dry-run`, then run `google-keep sync --yes`"),
        E::OtherAccount { .. } => CliError::new("other_account", EXIT_ERROR, e.to_string()).hint(
            "sign in to that account again, or sync this one into a folder of its own: \
             `google-keep --dir DIR --state-dir DIR sync`",
        ),
        E::OtherFolder { .. } => CliError::new("other_folder", EXIT_ERROR, e.to_string())
            .hint("give this folder a state of its own: `google-keep --dir DIR --state-dir DIR sync`"),
    }
}

fn io_failure(e: std::io::Error) -> CliError {
    failure(&engine::Error::Io(e))
}

/// One sync, under the folder's lock: the background service and `sync`
/// share the state, and the service holds the lock only while it syncs.
fn one_sync(paths: &Paths, options: Options) -> Result<Outcome, CliError> {
    let _lock = store::lock(&paths.state_dir, LOCK).map_err(io_failure)?;
    let client = Client::new();
    let engine = Engine {
        client: &client,
        folder: paths.folder.clone(),
        state_dir: paths.state_dir.clone(),
        options: options.clone(),
    };
    let result = engine.sync().map_err(|e| failure(&e));
    if !options.dry_run {
        record(paths, result.as_ref().err());
    }
    result
}

/// Notes the last failure (or clears it) for `status`.
fn record(paths: &Paths, error: Option<&CliError>) {
    let Ok(mut state) = State::load(&paths.state_dir) else {
        return;
    };
    let had = state.problem.is_some();
    state.problem = error.map(|e| Problem {
        code: e.code.clone(),
        message: e.message.clone(),
        hint: e.hint.clone(),
    });
    if had || state.problem.is_some() {
        let _ = state.save(&paths.state_dir);
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn sync_once(paths: &Paths, options: Options) -> Result<Response, CliError> {
    let outcome = one_sync(paths, options)?;
    let n = outcome.changes.len();
    let mut left = Vec::new();
    if !outcome.pending.is_empty() {
        left.push(format!("{} pending", outcome.pending.len()));
    }
    if !outcome.held.is_empty() {
        left.push(format!("{} held back", outcome.held.len()));
    }
    if !outcome.problems.is_empty() {
        left.push(format!("{} failed", outcome.problems.len()));
    }
    let mut summary = match (outcome.dry_run, n) {
        (true, 0) => "Nothing to do: already in sync".to_string(),
        (true, n) => format!("{} would be made", plural(n, "change", "changes")),
        (false, 0) => "In sync".to_string(),
        (false, n) => format!("{} made", plural(n, "change", "changes")),
    };
    if !left.is_empty() {
        if n == 0 {
            summary = left.join(", ");
        } else {
            summary = format!("{summary}, {}", left.join(", "));
        }
    }

    let line = |c: &engine::Change| match &c.to {
        Some(to) => format!("{} {} -> {to}", c.action, c.path),
        None => format!("{} {}", c.action, c.path),
    };
    let mut text: Vec<String> = outcome.changes.iter().map(line).collect();
    text.extend(
        outcome
            .pending
            .iter()
            .map(|w| format!("pending: {} {} ({})", w.action, w.path, w.reason)),
    );
    text.extend(
        outcome
            .held
            .iter()
            .map(|w| format!("held back: {} {} ({})", w.action, w.path, w.reason)),
    );
    text.extend(
        outcome
            .problems
            .iter()
            .map(|p| format!("failed: {} ({})", p.path, p.message)),
    );
    text.extend(
        outcome
            .not_synced
            .iter()
            .map(|s| format!("not synced: {} ({})", s.path, s.reason)),
    );
    text.extend(outcome.warnings.iter().map(|w| format!("warning: {w}")));
    text.push(summary.clone());
    // Held and failed changes need someone's attention; what a
    // download-only sync or a dry run did not send is what was asked for.
    let exit = if outcome.held.is_empty() && outcome.problems.is_empty() {
        0
    } else {
        EXIT_ERROR
    };
    Ok(Response::new(&outcome, summary)
        .human(text.join("\n"))
        .ids(outcome.changes.iter().map(line).collect())
        .count(n)
        .exit(exit))
}

fn run_forever(paths: &Paths) -> Result<Response, CliError> {
    let mut last = String::new();
    loop {
        let options = Options {
            settle: Some(SETTLE),
            ..Options::default()
        };
        // Said once, not every pass: the journal is not a place for the
        // same line every two minutes.
        let said = match one_sync(paths, options) {
            Ok(outcome) => {
                for c in &outcome.changes {
                    println!("{} {}", c.action, c.path);
                }
                let mut lines: Vec<String> = Vec::new();
                lines.extend(
                    outcome
                        .held
                        .iter()
                        .map(|w| format!("held back: {} ({})", w.path, w.reason)),
                );
                lines.extend(
                    outcome
                        .problems
                        .iter()
                        .map(|p| format!("failed: {} ({})", p.path, p.message)),
                );
                lines.extend(outcome.warnings.iter().map(|w| format!("warning: {w}")));
                lines.join("\n")
            }
            Err(e) => e.message,
        };
        if said != last {
            if !said.is_empty() {
                eprintln!("{said}");
            }
            last = said;
        }
        std::thread::sleep(INTERVAL);
    }
}

fn service_state(what: &str) -> bool {
    Command::new("systemctl")
        .args(["--user", "--quiet", what, SERVICE])
        .status()
        .is_ok_and(|s| s.success())
}

fn service(args: &[&str], now: &str, paths: &Paths) -> Result<Response, CliError> {
    let done = Command::new("systemctl").arg("--user").args(args).status();
    match done {
        Ok(status) if status.success() => {
            let summary = if now == "on" {
                format!("Google Keep sync is on: {}", paths.folder.display())
            } else {
                "Google Keep sync is off (the folder and its files stay)".to_string()
            };
            Ok(Response::new(json!({"sync": now, "folder": paths.folder}), summary))
        }
        Ok(_) => Err(
            CliError::new("error", EXIT_ERROR, format!("systemctl could not turn the sync {now}"))
                .hint(format!("see `systemctl --user status {SERVICE}`")),
        ),
        Err(e) => Err(CliError::new(
            "error",
            EXIT_ERROR,
            format!("systemctl could not be run: {e}"),
        )),
    }
}

fn status(paths: &Paths) -> Result<Response, CliError> {
    let state = State::load(&paths.state_dir).map_err(io_failure)?;
    let notes = state.files.values().filter(|b| !b.pending).count();
    let last_sync = state.last_sync_ms.map(|ms| rfc3339(ms / 1000));
    let running = service_state("is-active");
    let enabled = service_state("is-enabled");
    // None: the keyring could not be asked, which is not the same as signed out.
    let signed_in = match google_session::account() {
        Ok(_) => Some(true),
        Err(google_session::Error::SignedOut) => Some(false),
        Err(_) => None,
    };
    let data = json!({
        "sync": if running { "on" } else { "off" },
        "starts_at_login": enabled,
        "signed_in": signed_in,
        "folder": paths.folder,
        "notes": notes,
        "last_sync": last_sync,
        "problem": state.problem,
    });
    let mut text = vec![
        format!(
            "Sync: {}",
            if running {
                "on"
            } else {
                "off (turn it on with `google-keep start`)"
            }
        ),
        format!("Folder: {}", paths.folder.display()),
        format!("In sync: {}", plural(notes, "note", "notes")),
        format!("Last sync: {}", last_sync.as_deref().unwrap_or("never")),
    ];
    match signed_in {
        Some(false) => text.push(format!(
            "Not signed in to Google: {}",
            google_session::cli::SIGN_IN_HINT
        )),
        None => text.push("Sign-in state unknown: the keyring did not answer".to_string()),
        Some(true) => {}
    }
    if let Some(problem) = &state.problem {
        text.push(format!("Problem: {}", problem.message));
        if let Some(hint) = &problem.hint {
            text.push(format!("  {hint}"));
        }
    }
    let summary = match (&state.problem, running, signed_in) {
        (_, _, Some(false)) => "Not signed in to Google".to_string(),
        (Some(problem), _, _) => format!("Google Keep sync has a problem: {}", problem.message),
        (None, true, _) => format!("Google Keep sync is on, {} in sync", plural(notes, "note", "notes")),
        (None, false, _) => "Google Keep sync is off".to_string(),
    };
    // Signed out, the status is still the answer, but a script checking
    // the exit status learns it cannot sync.
    let exit = if signed_in == Some(false) { EXIT_ERROR } else { 0 };
    Ok(Response::new(data, summary).human(text.join("\n")).exit(exit))
}
