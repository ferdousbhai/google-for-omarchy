//! `google-session`: sign in, sign out, and say who is signed in. Output
//! follows the contract every product shares (`icloud_session::output`):
//! text on a terminal, the JSON envelope when piped; a failure is one JSON
//! line on stderr with a stable `code`, and exit 1.

use std::time::Duration;

use clap::{Parser, Subcommand};
use icloud_session::cli::EXIT_ERROR;
use icloud_session::output::{self, CliError, OutputFlags, Response};
use serde_json::json;

use crate::{Error, Service, auth, secrets, signin};

/// What to do about being signed out, for every tool's errors.
pub const SIGN_IN_HINT: &str = "run `google-session sign-in` (a person signs in in the window)";
const KEYRING_HINT: &str = "unlock the keyring (Secret Service, e.g. GNOME Keyring) and try again";
const NETWORK_HINT: &str = "check the network connection and try again";

const SKILL: &str = include_str!("../../docs/skills/google/SKILL.md");

const AFTER_HELP: &str = "\
One Google sign-in serves google-keep and google-photos. Google offers no
public API for a personal account's Keep notes or Photos library, so the
sign-in is the one an Android phone makes: the token it yields acts as a
phone signed in to the whole Google account. It is kept in the keyring
(Secret Service) and nowhere else. `sign-out` forgets it here; to end it at
Google too, remove the device under myaccount.google.com/device-activity.

Gmail, Calendar, Contacts, Tasks and Drive do not use this sign-in: see
docs/OTHER-GOOGLE-APPS.md.

Output: text on a terminal, a JSON envelope {\"ok\":true,\"data\",\"summary\"}
when piped. --json forces the envelope, --styled text, --quiet prints only
the data. A failure prints nothing on stdout: it is
{\"ok\":false,\"error\":{\"code\",\"message\",\"hint\"?}} on one line of
stderr, or error:/hint: lines on stderr in text mode.

Exit codes: 0 ok; 1 any failure, and status while signed out or after Google
ended the sign-in (`rejected: true`; the status is printed all the same). The error's code says what failed:
  usage, sign_in_required, session_rejected, sign_in_failed
  keyring_unavailable, offline, http, bad_response, io";

#[derive(Parser)]
#[command(
    name = "google-session",
    version,
    about = "The Google sign-in Google Keep and Google Photos share",
    after_help = AFTER_HELP
)]
struct Args {
    #[command(flatten)]
    out: OutputFlags,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Who is signed in.
    Status {
        /// Also ask Google whether the sign-in still works.
        #[arg(long)]
        check: bool,
    },
    /// Open Google's sign-in window and wait for a person to sign in.
    SignIn {
        /// Give up after this many minutes.
        #[arg(long, value_name = "MINUTES", default_value_t = 30)]
        timeout: u64,
    },
    /// Forget the sign-in on this computer.
    SignOut,
    /// Print the agent skill (how an agent uses these command lines).
    Skill,
}

/// An [`Error`] as every Google tool reports it.
pub fn failure(e: &Error) -> CliError {
    let message = e.to_string();
    match e {
        Error::SignedOut => CliError::new("sign_in_required", EXIT_ERROR, message).hint(SIGN_IN_HINT),
        Error::Rejected(_) => CliError::new("session_rejected", EXIT_ERROR, message).hint(SIGN_IN_HINT),
        Error::Keyring(_) => CliError::new("keyring_unavailable", EXIT_ERROR, message).hint(KEYRING_HINT),
        Error::Network(_) => CliError::new("offline", EXIT_ERROR, message).hint(NETWORK_HINT),
        Error::Http { .. } => CliError::new("http", EXIT_ERROR, message),
        Error::BadResponse(_) => CliError::new("bad_response", EXIT_ERROR, message),
        Error::SignIn(_) => CliError::new("sign_in_failed", EXIT_ERROR, message),
        Error::Io(_) => CliError::new("io", EXIT_ERROR, message),
    }
}

fn status(check: bool) -> Result<Response, CliError> {
    let Some(account) = secrets::load().map_err(|e| failure(&e))? else {
        return Ok(Response::new(json!({"signed_in": false}), "not signed in to Google")
            .human(format!("Not signed in to Google.\n{SIGN_IN_HINT}"))
            .exit(EXIT_ERROR));
    };
    let mut data = json!({"signed_in": true, "email": account.email});
    let mut summary = format!("signed in to Google as {}", account.email);
    if !check && auth::rejected(&account) {
        data["rejected"] = json!(true);
        return Ok(
            Response::new(data, format!("Google ended the sign-in of {}", account.email))
                .human(format!(
                    "Google ended the sign-in of {}.\n{SIGN_IN_HINT}",
                    account.email
                ))
                .exit(EXIT_ERROR),
        );
    }
    if check {
        let mut working = serde_json::Map::new();
        for service in [Service::Keep, Service::Photos] {
            auth::forget(service);
            auth::access_token(&account, service).map_err(|e| failure(&e))?;
            working.insert(service.name().into(), json!(true));
        }
        data["working"] = working.into();
        summary.push_str("; Google accepts the sign-in for Keep and Photos");
    }
    Ok(Response::new(data, summary))
}

fn command(cmd: Cmd) -> Result<Response, CliError> {
    match cmd {
        Cmd::Status { check } => status(check),
        Cmd::SignIn { timeout } => {
            eprintln!("Sign in to Google in the window that opened.");
            let account = signin::run(Duration::from_secs(timeout.max(1) * 60)).map_err(|e| failure(&e))?;
            Ok(Response::new(
                json!({"signed_in": true, "email": account.email}),
                format!("signed in to Google as {}", account.email),
            ))
        }
        Cmd::SignOut => {
            let had = crate::sign_out().map_err(|e| failure(&e))?;
            let summary = if had {
                "signed out of Google on this computer"
            } else {
                "was not signed in"
            };
            Ok(Response::new(
                json!({"signed_in": false, "was_signed_in": had}),
                summary,
            ))
        }
        Cmd::Skill => {
            print!("{SKILL}");
            Ok(Response::silent())
        }
    }
}

pub fn run() -> u8 {
    let args: Args = match output::parse() {
        Ok(a) => a,
        Err(code) => return code,
    };
    let mode = args.out.mode();
    match command(args.command) {
        Ok(response) => response.print(mode),
        Err(e) => e.report(mode),
    }
}
