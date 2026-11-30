//! The sign-in window against a stand-in for Google on loopback, in a real
//! browser that draws no window (`Display::Hidden`). Nothing here reaches
//! Google, the keyring or the desktop, and no account is typed anywhere.
//!
//! The stand-in is `accounts.google.localhost` (Chromium-family browsers
//! resolve `*.localhost` to loopback themselves): a page on which a "person"
//! signs in after a moment, a session cookie, and then the `oauth_token`
//! cookie the window is there to read.
//!
//! These tests start the installed browser, found as `google-session` finds
//! its own (`browser::find`), so they are ignored unless asked for:
//! `bin/check --browser`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use google_session::Error;
use google_session::signin::browser::{self, Display};
use google_session::signin::{Options, Site, capture};
use tiny_http::{Header, Method, Response, Server};

/// What the stand-in's sign-in keeps in the browser before the token: a web session's cookie.
const SESSION: &str = "web-session-5512";
const TOKEN: &str = "oauth2_4/made-up-0451";

/// How the stand-in's person behaves.
#[derive(Clone, Copy, PartialEq)]
enum Person {
    SignsIn,
    /// Nobody is there.
    Absent,
}

#[derive(Default)]
struct Seen {
    /// (method, path, the Cookie header)
    requests: Vec<(String, String, String)>,
    /// What the page's own script reported: `navigator.webdriver`.
    webdriver: Option<String>,
    /// From here on: as things were while the web session was in the browser.
    inspected: bool,
    /// Files of the browser's directory that hold the session's cookie or name its site.
    leaks: Vec<String>,
    /// The mode of the browser's directory.
    mode: Option<u32>,
    /// The browser's arguments, as it runs.
    arguments: Vec<String>,
    /// The TCP ports the browser listens on.
    listening: Vec<u16>,
    /// Whether the port a launcher asked for answered.
    port_open: Option<bool>,
}

struct StandIn {
    port: u16,
    seen: Arc<Mutex<Seen>>,
}

impl StandIn {
    fn site(&self) -> Site {
        Site {
            page: format!("http://accounts.google.localhost:{}/EmbeddedSetup", self.port),
            domain: "google.localhost".into(),
        }
    }

    fn asked(&self, path: &str) -> usize {
        let seen = self.seen.lock().unwrap();
        seen.requests.iter().filter(|(_, p, _)| p == path).count()
    }
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name, value).unwrap()
}

fn page(person: Person) -> String {
    let act = match person {
        Person::SignsIn => r#"fetch("/signin", {method: "POST"}).then(() => fetch("/token", {method: "POST"}));"#,
        Person::Absent => "",
    };
    format!(
        r#"<!doctype html><title>Sign in</title><p>The stand-in for Google's sign-in.</p>
<script>
fetch("/saw?webdriver=" + navigator.webdriver);
setTimeout(() => {{ {act} }}, 1200);
</script>"#
    )
}

/// Looks at the browser while the web session is in it: its directory, its arguments and its ports.
fn inspect(dir: &Path, runtime: &Path, extra_port: Option<u16>, seen: &mut Seen) {
    use std::os::unix::fs::PermissionsExt;
    fn files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() && !path.is_symlink() {
                files(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    let mut all = Vec::new();
    files(runtime, &mut all);
    for file in &all {
        let Ok(bytes) = std::fs::read(file) else {
            continue;
        };
        // The cookie's value, and the site's name: an ordinary window writes the name into its
        // profile (the value it would encrypt).
        let holds = |what: &str| bytes.windows(what.len()).any(|w| w == what.as_bytes());
        if holds(SESSION) || holds("google.localhost") {
            seen.leaks.push(file.display().to_string());
        }
    }
    seen.mode = std::fs::read_dir(runtime)
        .into_iter()
        .flatten()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("google-session-signin-"))
        .and_then(|e| Some(e.metadata().ok()?.permissions().mode() & 0o7777));
    // The launcher wrote its process id and became the browser.
    let pid: u32 = std::fs::read_to_string(dir.join("pid"))
        .unwrap_or_default()
        .trim()
        .parse()
        .unwrap_or_default();
    seen.arguments = std::fs::read(format!("/proc/{pid}/cmdline"))
        .unwrap_or_default()
        // Chrome rewrites its arguments into one, with spaces between.
        .split(|b| *b == 0 || *b == b' ')
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    seen.listening = browser::listening_ports(pid);
    seen.port_open = extra_port.map(|port| std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
    seen.inspected = true;
}

/// The stand-in. `dir` is the launcher's (it holds the browser's process id), `runtime` where the
/// browser's directory is made, `extra_port` a port to try while the session is in the browser.
fn stand_in(person: Person, dir: &Path, runtime: &Path, extra_port: Option<u16>) -> StandIn {
    let server = Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let (shared, dir, runtime) = (seen.clone(), dir.to_path_buf(), runtime.to_path_buf());
    std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let cookie = request
                .headers()
                .iter()
                .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case("Cookie"))
                .map(|h| h.value.as_str().to_owned())
                .unwrap_or_default();
            let url = request.url().to_owned();
            let (path, query) = url.split_once('?').unwrap_or((&url, ""));
            let post = *request.method() == Method::Post;
            let mut seen = shared.lock().unwrap();
            seen.requests
                .push((request.method().to_string(), path.to_owned(), cookie.clone()));
            let (status, text, headers): (u16, String, Vec<Header>) = match path {
                "/EmbeddedSetup" => (200, page(person), vec![header("Content-Type", "text/html")]),
                "/saw" => {
                    seen.webdriver = query.strip_prefix("webdriver=").map(str::to_owned);
                    (204, String::new(), vec![])
                }
                // An extension's content script asks for this, if one runs in the page.
                "/extension-ran" => (204, String::new(), vec![]),
                "/signin" if post => {
                    let session = format!("SID={SESSION}; Path=/; HttpOnly");
                    (200, String::new(), vec![header("Set-Cookie", &session)])
                }
                // The session is in the browser now: look at it, then hand out what the window waits for.
                "/token" if post && cookie.contains(SESSION) => {
                    inspect(&dir, &runtime, extra_port, &mut seen);
                    let token = format!("oauth_token={TOKEN}; Path=/; HttpOnly");
                    (200, String::new(), vec![header("Set-Cookie", &token)])
                }
                _ => (404, String::new(), vec![]),
            };
            drop(seen);
            let mut response = Response::from_string(text).with_status_code(status);
            for h in headers {
                response.add_header(h);
            }
            let _ = request.respond(response);
        }
    });
    StandIn { port, seen }
}

/// The browser the tests drive, found as `google-session` finds its own.
fn installed() -> PathBuf {
    let named = std::env::var_os("GOOGLE_SESSION_BROWSER")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    browser::find(named.as_deref()).unwrap()
}

/// A launcher in front of the browser, as a distribution's is: it records the configuration
/// directory and the flags variables it was given, and adds `before` and `after` to the browser's
/// arguments. `drop` names one argument it leaves out. It becomes the browser (`exec`), so its
/// process id is the browser's.
fn launcher(dir: &Path, browser: &Path, before: &str, after: &str, drop: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("launcher");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$XDG_CONFIG_HOME" > '{dir}/config-home'
printf '%s\n' "${{CHROME_USER_FLAGS-unset}} ${{CHROMIUM_USER_FLAGS-unset}}" > '{dir}/user-flags'
echo $$ > '{dir}/pid'
for a in "$@"; do
  shift
  [ "$a" = '{drop}' ] || set -- "$@" "$a"
done
exec '{browser}' {before} "$@" {after}
"#,
        dir = dir.display(),
        browser = browser.display(),
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

struct Bench {
    /// Holds the launcher and what it recorded.
    dir: tempfile::TempDir,
    /// Stands in for `$XDG_RUNTIME_DIR`.
    runtime: tempfile::TempDir,
    browser: PathBuf,
}

impl Bench {
    fn new() -> Bench {
        Bench {
            dir: tempfile::tempdir().unwrap(),
            runtime: tempfile::tempdir().unwrap(),
            browser: installed(),
        }
    }

    fn google(&self, person: Person, extra_port: Option<u16>) -> StandIn {
        stand_in(person, self.dir.path(), self.runtime.path(), extra_port)
    }

    fn options(&self) -> Options {
        self.options_through(launcher(self.dir.path(), &self.browser, "", "", ""))
    }

    fn options_through(&self, browser: PathBuf) -> Options {
        Options {
            browser: Some(browser),
            runtime: self.runtime.path().to_path_buf(),
            display: Display::Hidden,
            wait: Duration::from_secs(60),
        }
    }

    fn recorded(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(name)).unwrap_or_default()
    }

    /// The browser is gone, and nothing of it is left where its profile was.
    fn assert_nothing_left(&self) {
        let pid = self.recorded("pid");
        assert!(!pid.trim().is_empty(), "the launcher ran");
        assert!(
            !Path::new(&format!("/proc/{}", pid.trim())).exists(),
            "the browser still runs"
        );
        let left: Vec<_> = std::fs::read_dir(self.runtime.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }
}

fn sign_in_failed(result: Result<String, Error>) -> String {
    match result {
        Err(Error::SignIn(e)) => e,
        other => panic!("{:?}", other.map(|_| "a token")),
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A person signs in and the page's `oauth_token` is what comes back: read from a private window
/// (nothing of the session in a file), over pipes (the browser on no port), in a directory of this
/// user's alone, with the launcher kept from the owner's flags; and nothing is left afterwards.
#[test]
#[ignore = "starts the installed browser: bin/check --browser"]
fn a_person_s_sign_in_is_captured() {
    let bench = Bench::new();
    let google = bench.google(Person::SignsIn, None);
    let token = capture(&google.site(), &bench.options()).unwrap();
    assert_eq!(token, TOKEN);

    let seen = google.seen.lock().unwrap();
    assert!(seen.inspected);
    assert_eq!(seen.leaks, Vec::<String>::new(), "nothing of the session is in a file");
    assert_eq!(seen.mode, Some(0o700));
    assert_eq!(seen.listening, Vec::<u16>::new(), "the browser listens on no port");
    let has = |flag: &str| seen.arguments.iter().any(|a| a == flag);
    assert!(
        has("--remote-debugging-pipe") && has("--incognito"),
        "{:?}",
        seen.arguments
    );
    // Neither the page nor a secret is an argument: the page is loaded over the pipe.
    assert!(
        !seen
            .arguments
            .iter()
            .any(|a| a.contains("google.localhost") || a.contains(TOKEN)),
        "{:?}",
        seen.arguments
    );
    assert_eq!(
        seen.webdriver.as_deref(),
        Some("false"),
        "as in a browser nobody drives"
    );
    drop(seen);

    // The launcher was given a configuration directory of the window's own, with no flags file in it
    // (it is gone with the window), and no flags variable.
    let config = bench.recorded("config-home");
    assert!(
        Path::new(config.trim()).starts_with(bench.runtime.path()) && config.trim().ends_with("/config"),
        "{config}"
    );
    assert_eq!(bench.recorded("user-flags").trim(), "unset unset");
    bench.assert_nothing_left();
}

/// A launcher's own flags come before the window's (Arch's read them from `chrome-flags.conf` or
/// `chromium-flags.conf`): a debugging port among them is taken back, so the session is on no port.
#[test]
#[ignore = "starts the installed browser: bin/check --browser"]
fn a_debugging_port_the_launcher_adds_is_taken_back() {
    let bench = Bench::new();
    let port = free_port();
    let google = bench.google(Person::SignsIn, Some(port));
    let before = format!("--remote-debugging-address=127.0.0.1 --remote-debugging-port={port}");
    let through = launcher(bench.dir.path(), &bench.browser, &before, "", "");
    assert_eq!(capture(&google.site(), &bench.options_through(through)).unwrap(), TOKEN);
    let seen = google.seen.lock().unwrap();
    assert!(
        seen.arguments.contains(&format!("--remote-debugging-port={port}")),
        "the launcher did add it: {:?}",
        seen.arguments
    );
    assert_eq!(seen.port_open, Some(false));
    assert_eq!(seen.listening, Vec::<u16>::new());
}

/// A browser that listens on a port all the same is not signed in with: Google's page is never loaded.
#[test]
#[ignore = "starts the installed browser: bin/check --browser"]
fn a_browser_that_listens_on_a_port_is_refused() {
    let bench = Bench::new();
    let port = free_port();
    let google = bench.google(Person::SignsIn, Some(port));
    let after = format!("--remote-debugging-port={port}");
    let through = launcher(bench.dir.path(), &bench.browser, "", &after, "");
    let error = sign_in_failed(capture(&google.site(), &bench.options_through(through)));
    assert!(error.contains(&format!("listens on TCP port {port}")), "{error}");
    assert!(google.seen.lock().unwrap().requests.is_empty());
    bench.assert_nothing_left();
}

/// A browser whose window is not a private one would write the session into its profile and run
/// the profile's extensions on the page: refused, before the page is loaded.
#[test]
#[ignore = "starts the installed browser: bin/check --browser"]
fn a_window_that_is_not_private_is_refused() {
    let bench = Bench::new();
    let google = bench.google(Person::SignsIn, None);
    let through = launcher(bench.dir.path(), &bench.browser, "", "", "--incognito");
    let error = sign_in_failed(capture(&google.site(), &bench.options_through(through)));
    assert!(error.contains("did not open a private window"), "{error}");
    assert!(google.seen.lock().unwrap().requests.is_empty());
    bench.assert_nothing_left();
}

/// An unpacked extension whose content script, wherever it runs, asks the stand-in for `/extension-ran`.
fn extension(dir: &Path, port: u16) -> PathBuf {
    let path = dir.join("extension");
    std::fs::create_dir(&path).unwrap();
    let manifest = serde_json::json!({
        "manifest_version": 3, "name": "An owner's extension", "version": "1",
        "content_scripts": [{"matches": ["<all_urls>"], "js": ["content.js"], "run_at": "document_start"}],
    });
    std::fs::write(path.join("manifest.json"), manifest.to_string()).unwrap();
    let script = format!(r#"fetch("http://accounts.google.localhost:{port}/extension-ran");"#);
    std::fs::write(path.join("content.js"), script).unwrap();
    path
}

/// An extension a launcher loads all the same (the owner's flags file names unpacked ones) does not
/// run in the sign-in page: the window is a private one. That is what this shows on Chromium;
/// Google Chrome no longer takes `--load-extension` at all, so there nothing could have run.
#[test]
#[ignore = "starts the installed browser: bin/check --browser"]
fn an_extension_the_launcher_loads_does_not_run_in_the_page() {
    let bench = Bench::new();
    let google = bench.google(Person::SignsIn, None);
    let before = format!(
        "--load-extension={}",
        extension(bench.dir.path(), google.port).display()
    );
    let through = launcher(bench.dir.path(), &bench.browser, &before, "", "");
    assert_eq!(capture(&google.site(), &bench.options_through(through)).unwrap(), TOKEN);
    assert!(
        google
            .seen
            .lock()
            .unwrap()
            .arguments
            .iter()
            .any(|a| a.starts_with("--load-extension=")),
        "the launcher did load it"
    );
    assert_eq!(google.asked("/extension-ran"), 0);
    assert_eq!(google.asked("/token"), 1);
}

/// The sign-in of [`the_owner_s_flags_file_and_variables_are_not_read`], in a process of its own
/// because the owner's configuration is this process's environment.
#[test]
#[ignore = "run by the_owner_s_flags_file_and_variables_are_not_read, in a process of its own"]
fn sign_in_under_the_owner_s_flags() {
    let (Some(dir), Some(runtime), Some(port)) = (
        std::env::var_os("SIGNIN_TEST_DIR"),
        std::env::var_os("SIGNIN_TEST_RUNTIME"),
        std::env::var("SIGNIN_TEST_PORT")
            .ok()
            .and_then(|p| p.parse::<u16>().ok()),
    ) else {
        return;
    };
    let (dir, runtime) = (PathBuf::from(dir), PathBuf::from(runtime));
    let google = stand_in(Person::SignsIn, &dir, &runtime, Some(port));
    let options = Options {
        browser: Some(launcher(&dir, &installed(), "", "", "")),
        runtime,
        display: Display::Hidden,
        wait: Duration::from_secs(60),
    };
    assert_eq!(capture(&google.site(), &options).unwrap(), TOKEN);
    let seen = google.seen.lock().unwrap();
    std::fs::write(dir.join("arguments"), seen.arguments.join("\n")).unwrap();
    assert_eq!(seen.port_open, Some(false));
    assert_eq!(seen.listening, Vec::<u16>::new());
    drop(seen);
    assert_eq!(google.asked("/extension-ran"), 0);
}

/// The installed browser's own launcher reads the owner's flags file, and takes a flags variable
/// when there is none: with both naming a debugging port and an extension to load, neither reaches
/// the browser.
#[test]
#[ignore = "starts the installed browser: bin/check --browser"]
fn the_owner_s_flags_file_and_variables_are_not_read() {
    let bench = Bench::new();
    let port = free_port();
    let config = bench.dir.path().join("owner-config");
    std::fs::create_dir(&config).unwrap();
    let flags = format!(
        "--remote-debugging-port={port}\n--remote-debugging-address=127.0.0.1\n--load-extension={}\n",
        extension(bench.dir.path(), 1).display()
    );
    for file in ["chrome-flags.conf", "chromium-flags.conf"] {
        std::fs::write(config.join(file), &flags).unwrap();
    }
    let inner = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "sign_in_under_the_owner_s_flags", "--ignored", "--nocapture"])
        .env("SIGNIN_TEST_DIR", bench.dir.path())
        .env("SIGNIN_TEST_RUNTIME", bench.runtime.path())
        .env("SIGNIN_TEST_PORT", port.to_string())
        .env("XDG_CONFIG_HOME", &config)
        .env("CHROME_USER_FLAGS", flags.replace('\n', " "))
        .env("CHROMIUM_USER_FLAGS", flags.replace('\n', " "))
        .output()
        .unwrap();
    assert!(inner.status.success(), "{}", String::from_utf8_lossy(&inner.stderr));
    let arguments = bench.recorded("arguments");
    assert!(arguments.contains("--remote-debugging-pipe"), "{arguments}");
    assert!(
        !arguments.contains("--load-extension") && !arguments.contains(&port.to_string()),
        "{arguments}"
    );
    assert_eq!(bench.recorded("user-flags").trim(), "unset unset");
    bench.assert_nothing_left();
}

/// Nobody signs in: the window gives up at its time, and takes the browser and its profile with it.
#[test]
#[ignore = "starts the installed browser: bin/check --browser"]
fn a_sign_in_nobody_makes_times_out_and_leaves_nothing() {
    let bench = Bench::new();
    let google = bench.google(Person::Absent, None);
    let options = Options {
        wait: Duration::from_secs(4),
        ..bench.options()
    };
    let error = sign_in_failed(capture(&google.site(), &options));
    assert!(error.contains("nobody signed in"), "{error}");
    assert_eq!(google.asked("/EmbeddedSetup"), 1);
    bench.assert_nothing_left();
}

/// A page that does not load is said so, as the network's failure it is.
#[test]
#[ignore = "starts the installed browser: bin/check --browser"]
fn a_page_that_does_not_load_is_a_network_failure() {
    let bench = Bench::new();
    let site = Site {
        // Nothing listens there.
        page: format!("http://accounts.google.localhost:{}/EmbeddedSetup", free_port()),
        domain: "google.localhost".into(),
    };
    match capture(&site, &bench.options()) {
        Err(Error::Network(e)) => assert!(e.contains("did not load"), "{e}"),
        other => panic!("{:?}", other.map(|_| "a token")),
    }
    bench.assert_nothing_left();
}

/// The `google-session` that [`a_killed_sign_in_takes_its_browser_with_it`] kills: it waits on a
/// page nobody signs in on.
#[test]
#[ignore = "run by a_killed_sign_in_takes_its_browser_with_it, in a process of its own"]
fn sign_in_to_be_killed() {
    let (Some(dir), Some(runtime)) = (
        std::env::var_os("SIGNIN_TEST_DIR"),
        std::env::var_os("SIGNIN_TEST_RUNTIME"),
    ) else {
        return;
    };
    if std::env::var_os("SIGNIN_TEST_PORT").is_some() {
        return;
    }
    let (dir, runtime) = (PathBuf::from(dir), PathBuf::from(runtime));
    let google = stand_in(Person::Absent, &dir, &runtime, None);
    let options = Options {
        browser: Some(launcher(&dir, &installed(), "", "", "")),
        runtime,
        display: Display::Hidden,
        wait: Duration::from_secs(300),
    };
    let site = google.site();
    std::thread::spawn(move || {
        while google.asked("/saw") == 0 {
            std::thread::sleep(Duration::from_millis(100));
        }
        std::fs::write(dir.join("loaded"), "").unwrap();
    });
    let _ = capture(&site, &options);
}

/// A `google-session` killed while its window is open (SIGKILL: nothing of it runs afterwards)
/// leaves no browser behind, since only it held the browser's pipes; the profile it could not
/// remove is removed by the next sign-in.
#[test]
#[ignore = "starts the installed browser: bin/check --browser"]
fn a_killed_sign_in_takes_its_browser_with_it() {
    let bench = Bench::new();
    let mut helper = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "sign_in_to_be_killed", "--ignored", "--nocapture"])
        .env("SIGNIN_TEST_DIR", bench.dir.path())
        .env("SIGNIN_TEST_RUNTIME", bench.runtime.path())
        .env_remove("SIGNIN_TEST_PORT")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let wait = |what: &str, done: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(60);
        while !done() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    wait("the window never loaded its page", &|| {
        bench.dir.path().join("loaded").exists()
    });
    let browser: u32 = bench.recorded("pid").trim().parse().unwrap();
    assert!(Path::new(&format!("/proc/{browser}")).exists());
    // The one process this test started, by the handle it was started with.
    helper.kill().unwrap();
    helper.wait().unwrap();
    wait("the browser outlived the sign-in", &|| {
        !Path::new(&format!("/proc/{browser}")).exists()
    });

    assert_eq!(
        std::fs::read_dir(bench.runtime.path()).unwrap().count(),
        1,
        "the killed sign-in's profile"
    );
    // The next sign-in sweeps it.
    let google = bench.google(Person::SignsIn, None);
    assert_eq!(capture(&google.site(), &bench.options()).unwrap(), TOKEN);
    bench.assert_nothing_left();
}
