//! The `google-session` binary against a stand-in for Google's sign-in
//! endpoint, with a file in place of the keyring. Nothing here reaches
//! Google or the real keyring.

use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

/// A stand-in endpoint: answers every POST with `answer`, counting them.
struct Endpoint {
    url: String,
    hits: Arc<AtomicUsize>,
}

fn endpoint(status: u16, answer: &'static str) -> Endpoint {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}/auth", server.server_addr().to_ip().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    std::thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            assert!(
                body.contains("androidId=0123456789abcdef"),
                "the device id is sent: {body}"
            );
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = request.respond(tiny_http::Response::from_string(answer).with_status_code(status));
        }
    });
    Endpoint { url, hits }
}

fn run(dir: &Path, auth_url: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_google-session"))
        .args(args)
        .env("GOOGLE_SESSION_TEST_SECRET_FILE", dir.join("secret.json"))
        .env("GOOGLE_SESSION_AUTH_URL", auth_url)
        .env("XDG_RUNTIME_DIR", dir)
        .output()
        .unwrap()
}

fn sign_in(dir: &Path) {
    std::fs::write(
        dir.join("secret.json"),
        r#"{"email":"someone@example.com","master_token":"made-up-master","android_id":"0123456789abcdef"}"#,
    )
    .unwrap();
}

fn json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(bytes)))
}

#[test]
fn status_while_signed_out_prints_the_status_and_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), "http://127.0.0.1:1/auth", &["status", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(json(&out.stdout)["data"]["signed_in"], false);
}

#[test]
fn status_names_the_account_without_asking_google() {
    let dir = tempfile::tempdir().unwrap();
    sign_in(dir.path());
    let google = endpoint(200, "Auth=made-up-access\nExpiry=99999999999\n");
    let out = run(dir.path(), &google.url, &["status", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let v = json(&out.stdout);
    assert_eq!(v["data"]["email"], "someone@example.com");
    assert_eq!(google.hits.load(Ordering::SeqCst), 0);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("made-up-master"));
}

#[test]
fn check_asks_google_for_both_apps_and_keeps_the_tokens_out_of_the_output() {
    let dir = tempfile::tempdir().unwrap();
    sign_in(dir.path());
    let google = endpoint(200, "Auth=made-up-access\nExpiry=99999999999\n");
    let out = run(dir.path(), &google.url, &["status", "--check", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let v = json(&out.stdout);
    assert_eq!(v["data"]["working"]["keep"], true);
    assert_eq!(v["data"]["working"]["photos"], true);
    assert_eq!(google.hits.load(Ordering::SeqCst), 2);
    let shown = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!shown.contains("made-up-access") && !shown.contains("made-up-master"));

    // The access tokens are kept for the session, readable by the user only.
    use std::os::unix::fs::PermissionsExt;
    let cached = dir.path().join("google-session/keep.json");
    assert_eq!(std::fs::metadata(&cached).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn a_refused_sign_in_is_session_rejected_on_stderr() {
    let dir = tempfile::tempdir().unwrap();
    sign_in(dir.path());
    let google = endpoint(403, "Error=BadAuthentication\n");
    let out = run(dir.path(), &google.url, &["status", "--check", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let error = json(String::from_utf8_lossy(&out.stderr).lines().last().unwrap().as_bytes());
    assert_eq!(error["ok"], false);
    assert_eq!(error["error"]["code"], "session_rejected");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("BadAuthentication")
    );
    assert!(
        error["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("google-session sign-in")
    );

    // From then on a plain status says so without asking Google, until Google accepts it again.
    let asked = google.hits.load(Ordering::SeqCst);
    let out = run(dir.path(), &google.url, &["status", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let status = json(&out.stdout);
    assert_eq!(status["data"]["signed_in"], true);
    assert_eq!(status["data"]["rejected"], true);
    assert_eq!(google.hits.load(Ordering::SeqCst), asked);
    let google = endpoint(200, "Auth=made-up-access\nExpiry=9999999999\n");
    assert_eq!(
        run(dir.path(), &google.url, &["status", "--check", "--json"])
            .status
            .code(),
        Some(0)
    );
    let out = run(dir.path(), &google.url, &["status", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(json(&out.stdout)["data"].get("rejected").is_none());
}

#[test]
fn sign_out_forgets_the_account_and_the_cached_tokens() {
    let dir = tempfile::tempdir().unwrap();
    sign_in(dir.path());
    let google = endpoint(200, "Auth=made-up-access\nExpiry=99999999999\n");
    run(dir.path(), &google.url, &["status", "--check", "--json"]);
    let out = run(dir.path(), &google.url, &["sign-out", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(json(&out.stdout)["data"]["was_signed_in"], true);
    assert!(!dir.path().join("secret.json").exists());
    assert!(!dir.path().join("google-session").exists());
    let again = run(dir.path(), &google.url, &["sign-out", "--json"]);
    assert_eq!(json(&again.stdout)["data"]["was_signed_in"], false);
}

#[test]
fn a_usage_error_is_the_contract_error_when_piped() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), "http://127.0.0.1:1/auth", &["no-such-command"]);
    assert_eq!(out.status.code(), Some(1));
    let error = json(String::from_utf8_lossy(&out.stderr).lines().last().unwrap().as_bytes());
    assert_eq!(error["error"]["code"], "usage");
}
