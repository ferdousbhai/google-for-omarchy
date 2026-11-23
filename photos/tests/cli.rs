//! The command line, run as the built binary against the stand-in for
//! Google (`support`), every command end to end. HOME, the XDG variables and
//! the keyring's stand-in point into a temp directory, so a mistake cannot
//! reach the real account, catalog or ~/Pictures.

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;
use support::{Fake, Media};

/// 2023-11-14T22:13:20Z.
const NOV_2023: i64 = 1_700_000_000_000;
/// 2024-02-01T00:00:00Z.
const FEB_2024: i64 = 1_706_745_600_000;
const DAY: i64 = 86_400_000;

struct Env {
    fake: Fake,
    root: PathBuf,
    _tmp: tempfile::TempDir,
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn of(out: Output) -> Run {
        Run {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// The `data` of the envelope on stdout (whatever the exit code: a
    /// batch reports its items and exits 1).
    fn data(&self) -> Value {
        let v: Value = serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}):\n{}\nstderr:\n{}", self.stdout, self.stderr));
        assert_eq!(v["ok"], true, "not a success envelope: {v}\nstderr:\n{}", self.stderr);
        assert!(v["summary"].is_string(), "{v}");
        v["data"].clone()
    }

    fn ok(&self) -> Value {
        assert_eq!(self.code, 0, "stdout:\n{}\nstderr:\n{}", self.stdout, self.stderr);
        self.data()
    }

    /// The error object: the only thing on stderr, on one line, with nothing on stdout.
    fn error(&self) -> Value {
        assert_eq!(self.code, 1, "stdout:\n{}\nstderr:\n{}", self.stdout, self.stderr);
        assert_eq!(self.stdout, "", "a failure prints nothing on stdout");
        let line = self.stderr.trim_end();
        assert!(!line.contains('\n'), "more than one line on stderr:\n{line}");
        let v: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("stderr is not JSON ({e}):\n{line}"));
        assert_eq!(v["ok"], false, "{v}");
        v["error"].clone()
    }

    fn lines(&self) -> Vec<&str> {
        self.stdout.lines().collect()
    }
}

impl Env {
    fn new(library: Vec<Media>) -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        std::fs::write(
            root.join("secret.json"),
            r#"{"email":"someone@example.com","master_token":"made-up-master-token","android_id":"0123456789abcdef"}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join("run")).unwrap();
        Env {
            fake: Fake::start(library),
            root,
            _tmp: tmp,
        }
    }

    fn sign_out(&self) {
        std::fs::remove_file(self.root.join("secret.json")).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_google-photos"));
        c.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.join("home"))
            .env("XDG_DATA_HOME", self.root.join("home/.local/share"))
            .env("XDG_CONFIG_HOME", self.root.join("home/.config"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("GOOGLE_SESSION_TEST_SECRET_FILE", self.root.join("secret.json"))
            .env("GOOGLE_SESSION_AUTH_URL", format!("{}/auth", self.fake.url))
            .env("GOOGLE_PHOTOS_API_URL", &self.fake.url)
            .env("GOOGLE_PHOTOS_DOWNLOAD_URL", &self.fake.url)
            .env("GOOGLE_PHOTOS_UPLOAD_URL", &self.fake.url)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    /// Runs with the XDG directories under the temp HOME.
    fn bare(&self, args: &[&str]) -> Run {
        Run::of(self.command(args).output().unwrap())
    }

    /// Runs with `--data-dir`: catalog, settings and library under one folder.
    fn run(&self, args: &[&str]) -> Run {
        let dir = self.root.join("data-dir");
        let mut all = vec!["--data-dir", dir.to_str().unwrap()];
        all.extend_from_slice(args);
        self.bare(&all)
    }

    fn library(&self) -> PathBuf {
        self.root.join("data-dir/library")
    }

    /// The files under `dir`, relative to it, sorted; hidden ones too.
    fn files(&self, dir: &Path) -> Vec<String> {
        fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, base, out);
                } else {
                    out.push(path.strip_prefix(base).unwrap().to_string_lossy().into_owned());
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    fn ids(&self, args: &[&str]) -> Vec<String> {
        let mut all = args.to_vec();
        all.push("--ids-only");
        let run = self.run(&all);
        assert_eq!(run.code, 0, "{}", run.stderr);
        run.lines().iter().map(|s| s.to_string()).collect()
    }
}

/// Seven items over three months: five in the library, two in the trash.
fn library() -> Vec<Media> {
    vec![
        Media::photo("key-a", "IMG_0001.HEIC", NOV_2023),
        Media {
            favorite: true,
            place: Some("Suomenlinna".into()),
            ..Media::photo("key-b", "IMG_0002.HEIC", NOV_2023 + DAY)
        },
        Media::video("key-c", "clip.mp4", NOV_2023 + 2 * DAY),
        Media {
            archived: true,
            ..Media::photo("key-d", "receipt.jpg", FEB_2024 - 1)
        },
        Media::photo("key-e", "IMG_0003.HEIC", FEB_2024),
        Media {
            trashed: true,
            ..Media::photo("key-t1", "blurry.jpg", NOV_2023 + 3 * DAY)
        },
        Media {
            trashed: true,
            ..Media::video("key-t2", "pocket.mp4", NOV_2023 + 4 * DAY)
        },
    ]
}

fn bytes_of(key: &str) -> Vec<u8> {
    format!("original bytes of {key}").into_bytes()
}

#[test]
fn signed_out_is_one_json_line_on_stderr_and_exit_1() {
    let env = Env::new(library());
    env.sign_out();
    let error = env.run(&["sync", "--json"]).error();
    assert_eq!(error["code"], "sign_in_required");
    assert!(error["hint"].as_str().unwrap().contains("google-session sign-in"));
    assert_eq!(env.fake.state().requests.len(), 0, "nothing was asked of Google");

    // `status` still reports, and exits 1.
    let status = env.run(&["status"]);
    assert_eq!(status.code, 1);
    let data = status.data();
    assert_eq!(data["signed_in"], false);
    assert_eq!(data["catalog_exists"], false);

    // Google ending the sign-in reads as that.
    let env = Env::new(library());
    env.fake.state().signed_out = true;
    assert_eq!(env.run(&["sync"]).error()["code"], "session_rejected");
}

#[test]
fn the_first_sync_lists_everything_page_by_page_and_the_next_only_changes() {
    let env = Env::new(library());
    env.fake.state().page_size = 3;
    let report = env.run(&["sync"]).ok();
    assert_eq!(report["mode"], "full");
    assert_eq!(report["items"], 5, "the two in the trash are not counted");
    assert_eq!(report["removed"], 0);
    // Three pages of the first listing, then the (empty) changes since.
    assert_eq!(report["pages"], 4);
    assert_eq!(
        env.fake.state().count("POST /6439526531001121323/18047484249733410717"),
        4
    );
    assert_eq!(env.fake.state().count("POST /auth"), 1);

    let status = env.run(&["status"]).ok();
    assert_eq!(
        (
            &status["items"],
            &status["photos"],
            &status["videos"],
            &status["trashed"]
        ),
        (&5.into(), &4.into(), &1.into(), &2.into())
    );
    assert_eq!(status["signed_in"], true);
    assert_eq!(status["incremental_sync_ready"], true);
    assert_eq!(status["downloaded"], 0);
    assert_eq!(status["download_mode"], "on_demand");
    assert!(status["last_sync"].is_string());

    // Newest first; the trash is left out unless asked for.
    assert_eq!(env.ids(&["list"]), ["key-e", "key-d", "key-c", "key-b", "key-a"]);
    assert_eq!(env.ids(&["list", "--trashed"]), ["key-t2", "key-t1"]);

    // Nothing changed: one call, nothing updated.
    let before = env.fake.state().requests.len();
    let report = env.run(&["sync"]).ok();
    assert_eq!(
        (&report["mode"], &report["items"], &report["pages"]),
        (&"incremental".into(), &0.into(), &1.into())
    );
    assert_eq!(
        env.fake.state().requests.len(),
        before + 1,
        "the cached access token was used"
    );

    // One added, one made a favorite, one moved to the trash, one gone for
    // good, one restored from the trash; listed a page at a time.
    {
        let mut s = env.fake.state();
        s.page_size = 2;
        s.put(Media::photo("key-f", "IMG_0004.HEIC", FEB_2024 + DAY));
        s.edit("key-a", |m| m.favorite = true);
        s.edit("key-c", |m| m.trashed = true);
        s.remove("key-d");
        s.edit("key-t1", |m| m.trashed = false);
    }
    let report = env.run(&["sync"]).ok();
    assert_eq!(report["mode"], "incremental");
    assert_eq!(report["items"], 3, "added, changed, restored");
    assert_eq!(report["removed"], 2, "trashed and gone");
    assert_eq!(report["pages"], 3, "five changes, two at a time");
    assert_eq!(env.ids(&["list"]), ["key-f", "key-e", "key-t1", "key-b", "key-a"]);
    assert_eq!(env.ids(&["list", "--trashed"]), ["key-t2", "key-c"]);
    assert_eq!(env.ids(&["list", "--favorites"]), ["key-b", "key-a"]);
    assert_eq!(env.run(&["info", "key-d"]).error()["code"], "not_found");
}

#[test]
fn a_sync_stopped_between_pages_goes_on_where_it_stopped() {
    let env = Env::new(library());
    {
        let mut s = env.fake.state();
        s.page_size = 2;
        // The first answer arrives, the second page does not.
        s.fail_listing_from = 2;
    }
    let error = env.run(&["sync"]).error();
    assert_eq!(error["code"], "http");
    assert_eq!(env.ids(&["list"]).len(), 2, "the first page was kept");
    assert_eq!(env.run(&["status"]).ok()["incremental_sync_ready"], false);

    env.fake.state().fail_listing_from = 0;
    let before = env.fake.state().requests.len();
    let report = env.run(&["sync"]).ok();
    assert_eq!(report["mode"], "full");
    // Pages two to four of the listing and the changes since: the first page was not asked for again.
    assert_eq!(report["pages"], 4);
    assert_eq!(env.fake.state().requests.len(), before + 4);
    assert_eq!(env.ids(&["list"]).len(), 5);

    // The same for a listing of changes: stopped after its first page, the
    // rest comes with the next sync, and nothing is lost.
    {
        let mut s = env.fake.state();
        s.page_size = 1;
        s.put(Media::photo("key-f", "IMG_0004.HEIC", FEB_2024 + DAY));
        s.put(Media::photo("key-g", "IMG_0005.HEIC", FEB_2024 + 2 * DAY));
        s.remove("key-a");
        s.fail_listing_from = s.count("POST /6439526531001121323/18047484249733410717") + 2;
    }
    assert_eq!(env.run(&["sync"]).error()["code"], "http");
    assert_eq!(env.ids(&["list"]).len(), 6, "only the first change is in");
    env.fake.state().fail_listing_from = 0;
    env.run(&["sync"]).ok();
    assert_eq!(
        env.ids(&["list"]),
        ["key-g", "key-f", "key-e", "key-d", "key-c", "key-b"]
    );
}

#[test]
fn a_full_sync_forgets_what_google_no_longer_has_and_keeps_saved_paths() {
    let env = Env::new(library());
    env.run(&["sync"]).ok();
    env.run(&["download", "key-a", "key-b"]).ok();
    // Gone with no change recorded, as when the sync token is too old to tell.
    env.fake.state().vanish("key-b");
    env.run(&["sync"]).ok();
    assert_eq!(env.ids(&["list"]).len(), 5, "an incremental sync cannot know");

    let report = env.run(&["sync", "--full"]).ok();
    assert_eq!(
        (&report["mode"], &report["items"], &report["removed"]),
        (&"full".into(), &4.into(), &1.into())
    );
    assert_eq!(env.ids(&["list"]), ["key-e", "key-d", "key-c", "key-a"]);
    let info = env.run(&["info", "key-a"]).ok();
    assert!(info["local_path"].as_str().unwrap().ends_with("2023/11/IMG_0001.HEIC"));
    // The file of the item that is gone stays where it is.
    assert_eq!(
        env.files(&env.library()),
        ["2023/11/IMG_0001.HEIC", "2023/11/IMG_0002.HEIC"]
    );
}

#[test]
fn list_narrows_by_date_kind_marks_and_text() {
    let env = Env::new(library());
    // Reading before any sync says what to do.
    let error = env.run(&["list"]).error();
    assert_eq!(error["code"], "not_found");
    assert!(error["hint"].as_str().unwrap().contains("google-photos sync"));
    env.run(&["sync"]).ok();

    assert_eq!(env.ids(&["list", "--kind", "video"]), ["key-c"]);
    assert_eq!(env.ids(&["list", "--kind", "photo"]).len(), 4);
    assert_eq!(env.ids(&["list", "--favorites"]), ["key-b"]);
    assert_eq!(env.ids(&["list", "--archived"]), ["key-d"]);
    assert_eq!(env.ids(&["list", "--since", "2024-02-01"]), ["key-e"]);
    assert_eq!(
        env.ids(&["list", "--until", "2024-02-01"]),
        ["key-d", "key-c", "key-b", "key-a"]
    );
    assert_eq!(
        env.ids(&["list", "--since", "2023-11-15", "--until", "2023-11-17"]),
        ["key-c", "key-b"]
    );
    assert_eq!(env.ids(&["list", "--text", "suomen"]), ["key-b"]);
    assert_eq!(env.ids(&["list", "--text", "img_000"]), ["key-e", "key-b", "key-a"]);
    assert_eq!(env.ids(&["list", "--limit", "2"]), ["key-e", "key-d"]);
    assert_eq!(env.ids(&["list", "--trashed", "--kind", "video"]), ["key-t2"]);
    assert_eq!(env.run(&["list", "--kind", "photo", "--count"]).stdout.trim(), "4");

    let rows = env.run(&["list", "--text", "suomen"]).ok();
    let row = &rows[0];
    assert_eq!(row["id"], "key-b");
    assert_eq!(row["filename"], "IMG_0002.HEIC");
    assert_eq!(row["created"], "2023-11-15T22:13:20Z");
    assert_eq!(row["created_unix"], 1_700_086_400);
    assert_eq!(row["kind"], "photo");
    assert_eq!(row["size"], bytes_of("key-b").len());
    assert_eq!((&row["width"], &row["height"]), (&4000.into(), &3000.into()));
    assert_eq!(
        (&row["favorite"], &row["archived"], &row["trashed"]),
        (&true.into(), &false.into(), &false.into())
    );
    assert_eq!(row["place"], "Suomenlinna");
    assert_eq!(row["local_path"], Value::Null);

    let info = env.run(&["info", "key-c"]).ok();
    assert_eq!((&info["kind"], &info["duration_ms"]), (&"video".into(), &4000.into()));
    assert_eq!(info["timezone_offset"], 7200);
    assert_eq!(info["sha1"].as_str().unwrap().len(), 40);
    assert_eq!(info["original_quality"], true);

    let error = env.run(&["list", "--since", "soon"]).error();
    assert_eq!(error["code"], "usage");
}

#[test]
fn download_saves_the_checked_original_by_year_and_month_and_never_twice() {
    let env = Env::new(library());
    env.run(&["sync"]).ok();
    let done = env.run(&["download", "key-a", "key-c", "key-e"]).ok();
    let library = env.library();
    for (i, (id, path)) in [
        ("key-a", "2023/11/IMG_0001.HEIC"),
        ("key-c", "2023/11/clip.mp4"),
        ("key-e", "2024/02/IMG_0003.HEIC"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(done[i]["id"], id);
        assert_eq!(done[i]["downloaded"], true);
        assert_eq!(done[i]["path"], library.join(path).to_str().unwrap());
        // The video is the video, not the poster `=d` would give.
        assert_eq!(std::fs::read(library.join(path)).unwrap(), bytes_of(id));
    }
    assert_eq!(
        env.files(&library),
        ["2023/11/IMG_0001.HEIC", "2023/11/clip.mp4", "2024/02/IMG_0003.HEIC"]
    );
    assert_eq!(env.fake.state().count("GET /dl/"), 3);
    assert_eq!(env.fake.state().count("GET /dl/key-c=dv"), 1);
    assert_eq!(env.run(&["status"]).ok()["downloaded"], 3);
    assert!(env.run(&["info", "key-a"]).ok()["local_path"].is_string());

    // Asked again: there already, and Google is not asked.
    let again = env.run(&["download", "key-a", "key-a", "--json"]);
    let data = again.ok();
    assert_eq!(data.as_array().unwrap().len(), 2, "one entry per id asked for");
    assert_eq!(data[0]["downloaded"], false);
    assert_eq!(env.fake.state().count("GET /dl/"), 3);
    assert_eq!(env.ids(&["download", "key-a"]), ["key-a"]);

    // Deleting the file deletes nothing at Google, and nothing brings it
    // back until a download is asked for.
    std::fs::remove_file(library.join("2023/11/IMG_0001.HEIC")).unwrap();
    env.run(&["sync"]).ok();
    assert_eq!(env.fake.state().count("GET /dl/"), 3);
    assert_eq!(env.run(&["info", "key-a"]).ok()["local_path"], Value::Null);
    assert_eq!(env.ids(&["list"]).len(), 5);
    assert_eq!(env.run(&["download", "key-a"]).ok()[0]["downloaded"], true);
    assert_eq!(env.fake.state().count("GET /dl/key-a=d"), 2);

    // Text mode prints the paths.
    let text = env.run(&["download", "key-a", "key-e", "--styled"]);
    assert_eq!(text.code, 0);
    assert_eq!(
        text.lines(),
        [
            library.join("2023/11/IMG_0001.HEIC").to_str().unwrap(),
            library.join("2024/02/IMG_0003.HEIC").to_str().unwrap()
        ]
    );
}

#[test]
fn a_file_already_in_the_folder_is_found_and_another_is_never_replaced() {
    let env = Env::new(library());
    env.run(&["sync"]).ok();
    let month = env.library().join("2023/11");
    std::fs::create_dir_all(&month).unwrap();
    // The same photo, as iCloud Photos would have downloaded it.
    std::fs::write(month.join("IMG_0001.HEIC"), bytes_of("key-a")).unwrap();
    // Somebody else's file under the second photo's name, of the same size.
    let theirs: Vec<u8> = bytes_of("key-b").iter().map(|b| b.to_ascii_uppercase()).collect();
    std::fs::write(month.join("IMG_0002.HEIC"), &theirs).unwrap();

    let done = env.run(&["download", "key-a", "key-b"]).ok();
    assert_eq!(done[0]["downloaded"], false);
    assert_eq!(done[0]["path"], month.join("IMG_0001.HEIC").to_str().unwrap());
    assert_eq!(done[1]["downloaded"], true);
    assert_eq!(done[1]["path"], month.join("IMG_0002 (2).HEIC").to_str().unwrap());
    assert_eq!(env.fake.state().count("GET /dl/"), 1, "only the second was fetched");
    assert_eq!(std::fs::read(month.join("IMG_0002.HEIC")).unwrap(), theirs);
    assert_eq!(
        std::fs::read(month.join("IMG_0002 (2).HEIC")).unwrap(),
        bytes_of("key-b")
    );
    assert_eq!(
        env.files(&env.library()),
        [
            "2023/11/IMG_0001.HEIC",
            "2023/11/IMG_0002 (2).HEIC",
            "2023/11/IMG_0002.HEIC"
        ]
    );
}

#[test]
fn a_download_that_does_not_match_googles_checksum_fails_that_item_only() {
    let env = Env::new(library());
    env.run(&["sync"]).ok();
    env.fake.state().corrupt.insert("key-b".into());
    env.fake.state().broken.insert("key-e".into());
    let run = env.run(&["download", "key-a", "key-b", "key-e"]);
    assert_eq!(run.code, 1);
    let data = run.data();
    assert_eq!(data[0]["downloaded"], true);
    assert_eq!(data[1]["code"], "checksum_mismatch");
    assert!(data[1]["error"].as_str().unwrap().contains("checksum"));
    assert!(data[1].get("path").is_none());
    assert_eq!(data[2]["code"], "http");
    assert_eq!(
        env.files(&env.library()),
        ["2023/11/IMG_0001.HEIC"],
        "nothing of the bad ones is left"
    );
    assert_eq!(
        env.run(&["download", "key-a", "key-b", "--ids-only"]).lines(),
        ["key-a"]
    );

    // Text mode: the failure is on stderr, the exit code still 1.
    let text = env.run(&["download", "key-b", "--styled"]);
    assert_eq!((text.code, text.stdout.as_str()), (1, ""));
    assert!(text.stderr.starts_with("error: key-b: "), "{}", text.stderr);
}

#[test]
fn download_all_fetches_what_is_missing_and_goes_on_after_being_killed() {
    let env = Env::new(library());
    env.run(&["sync"]).ok();
    // Newest first: key-e, key-d, then key-c, which never answers.
    env.fake.state().stall = Some("key-c".into());
    let child = env
        .command(&[
            "--data-dir",
            env.root.join("data-dir").to_str().unwrap(),
            "download",
            "--all",
        ])
        .spawn()
        .unwrap();
    env.fake.wait_for_stall();
    let mut child = child;
    child.kill().unwrap();
    child.wait().unwrap();
    env.fake.release();

    let left = env.files(&env.library());
    assert_eq!(left.len(), 3, "{left:?}");
    assert_eq!(
        (left[1].as_str(), left[2].as_str()),
        ("2024/01/receipt.jpg", "2024/02/IMG_0003.HEIC")
    );
    // What the killed download left: its (empty) temporary file, under no item's name.
    assert!(
        left[0].starts_with("2023/11/.google-photos-") && left[0].ends_with(".part"),
        "{left:?}"
    );

    let before = env.fake.state().count("GET /dl/");
    let done = env.run(&["download", "--all"]).ok();
    let ids: Vec<&str> = done
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["key-c", "key-b", "key-a"],
        "the two that were saved are not asked for again"
    );
    assert_eq!(env.fake.state().count("GET /dl/"), before + 3);
    let visible: Vec<String> = env
        .files(&env.library())
        .into_iter()
        .filter(|f| !f.contains("/."))
        .collect();
    assert_eq!(
        visible,
        [
            "2023/11/IMG_0001.HEIC",
            "2023/11/IMG_0002.HEIC",
            "2023/11/clip.mp4",
            "2024/01/receipt.jpg",
            "2024/02/IMG_0003.HEIC"
        ]
    );
    assert_eq!(env.run(&["status"]).ok()["downloaded"], 5);

    // Nothing is missing now; the trash was never part of it.
    let nothing = env.run(&["download", "--all"]);
    assert_eq!(nothing.ok(), serde_json::json!([]));
    assert_eq!(env.fake.state().count("GET /dl/key-t"), 0);
}

#[test]
fn an_item_in_the_trash_is_downloaded_only_when_asked_for_by_name() {
    let env = Env::new(library());
    env.run(&["sync"]).ok();
    let error = env.run(&["download", "key-a", "key-t1"]).error();
    assert_eq!(error["code"], "in_trash");
    assert!(error["hint"].as_str().unwrap().contains("--trashed"));
    assert_eq!(env.fake.state().count("GET /dl/"), 0, "nothing was fetched");
    let done = env.run(&["download", "--trashed", "key-t1"]).ok();
    assert_eq!(done[0]["downloaded"], true);
    assert_eq!(env.files(&env.library()), ["2023/11/blurry.jpg"]);

    assert_eq!(
        env.run(&["download", "key-a", "no-such-key"]).error()["code"],
        "not_found"
    );
    assert_eq!(env.run(&["download"]).error()["code"], "usage");
    assert_eq!(env.run(&["download", "--all", "key-a"]).error()["code"], "usage");
}

#[test]
fn an_access_token_that_ended_early_is_renewed_once() {
    let env = Env::new(library());
    env.run(&["sync"]).ok();
    env.fake.state().expire_token();
    env.run(&["sync"]).ok();
    assert_eq!(env.fake.state().count("POST /auth"), 2);
    env.fake.state().expire_token();
    assert_eq!(env.run(&["download", "key-a"]).ok()[0]["downloaded"], true);
    assert_eq!(env.fake.state().count("POST /auth"), 3);
    assert_eq!(
        env.fake.state().count("GET /dl/key-a=d"),
        2,
        "refused once, then served"
    );
}

#[test]
fn the_preferences_are_kept_and_download_all_follows_every_sync() {
    let env = Env::new(library());
    let shown = env.run(&["config"]).ok();
    assert_eq!(shown["download"], "on_demand");
    assert_eq!(shown["saved"], false);
    assert_eq!(shown["library_dir"], env.library().to_str().unwrap());

    let elsewhere = env.root.join("elsewhere");
    let saved = env
        .run(&[
            "config",
            "--download",
            "all",
            "--library-dir",
            elsewhere.to_str().unwrap(),
        ])
        .ok();
    assert_eq!((&saved["download"], &saved["saved"]), (&"all".into(), &true.into()));
    assert_eq!(env.run(&["status"]).ok()["download_mode"], "all");

    // Not when told not to.
    let report = env.run(&["sync", "--no-download"]).ok();
    assert!(report.get("downloaded").is_none());
    assert_eq!(env.fake.state().count("GET /dl/"), 0);

    env.fake.state().broken.insert("key-d".into());
    let run = env.run(&["sync"]);
    assert_eq!(run.code, 1, "a download failed");
    let report = run.data();
    assert_eq!(
        (&report["downloaded"], &report["download_failed"]),
        (&4.into(), &1.into())
    );
    assert_eq!(env.files(&elsewhere).len(), 4);
    assert!(env.files(&env.library()).is_empty());

    env.fake.state().broken.clear();
    let report = env.run(&["sync"]).ok();
    assert_eq!(
        (&report["downloaded"], &report["download_failed"]),
        (&1.into(), &0.into())
    );

    // `--dir` names another folder for one run; the files there are looked for there.
    let scratch = env.root.join("scratch");
    let done = env.run(&["--dir", scratch.to_str().unwrap(), "download", "key-a"]).ok();
    assert_eq!(done[0]["path"], scratch.join("2023/11/IMG_0001.HEIC").to_str().unwrap());
    assert_eq!(
        env.run(&["download", "--all"]).ok().as_array().unwrap().len(),
        1,
        "the folder's own copy is found again"
    );
    assert_eq!(env.fake.state().count("GET /dl/key-a=d"), 2);
}

#[test]
fn without_data_dir_the_catalog_is_in_xdg_and_originals_in_pictures() {
    let env = Env::new(library());
    env.bare(&["sync"]).ok();
    let status = env.bare(&["status"]).ok();
    let home = env.root.join("home");
    assert_eq!(
        status["catalog"],
        home.join(".local/share/google-photos/catalog.db").to_str().unwrap()
    );
    assert_eq!(status["library_dir"], home.join("Pictures").to_str().unwrap());
    assert_eq!(
        status["settings"],
        home.join(".config/google-photos/settings.json").to_str().unwrap()
    );
    let done = env.bare(&["download", "key-a"]).ok();
    assert_eq!(
        done[0]["path"],
        home.join("Pictures/2023/11/IMG_0001.HEIC").to_str().unwrap()
    );
}

#[test]
fn upload_sends_a_new_file_once_and_trash_moves_items_to_the_trash() {
    let env = Env::new(library());
    env.run(&["sync"]).ok();
    let new = env.root.join("new photo.jpg");
    std::fs::write(&new, b"bytes Google does not have").unwrap();
    let known = env.root.join("renamed copy.heic");
    std::fs::write(&known, bytes_of("key-a")).unwrap();
    let missing = env.root.join("missing.jpg");

    let run = env.run(&[
        "upload",
        new.to_str().unwrap(),
        known.to_str().unwrap(),
        missing.to_str().unwrap(),
    ]);
    assert_eq!(run.code, 1, "one file does not exist");
    let data = run.data();
    assert_eq!(
        (&data["uploaded"], &data["duplicates"], &data["failed"]),
        (&1.into(), &1.into(), &1.into())
    );
    assert_eq!(data["files"][0]["duplicate"], false);
    let id = data["files"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        (&data["files"][1]["id"], &data["files"][1]["duplicate"]),
        (&"key-a".into(), &true.into())
    );
    assert_eq!(data["files"][2]["code"], "io");
    assert_eq!(data["sync"]["items"], 1);
    assert_eq!(
        env.fake.state().count("PUT /data/upload/uploadmedia/interactive"),
        1,
        "the duplicate was not sent"
    );
    // The sync afterwards put it in the catalog.
    let info = env.run(&["info", &id]).ok();
    assert_eq!(info["filename"], "new photo.jpg");
    assert_eq!(info["size"], 26);
    // Uploading does not move or record the local file.
    assert!(new.exists());
    assert_eq!(info["local_path"], Value::Null);

    // A file Google does not accept.
    env.fake.state().reject_uploads = true;
    let other = env.root.join("other.jpg");
    std::fs::write(&other, b"more bytes").unwrap();
    let run = env.run(&["upload", other.to_str().unwrap(), "--no-sync"]);
    assert_eq!(run.code, 1);
    assert!(
        run.data()["files"][0]["error"]
            .as_str()
            .unwrap()
            .contains("did not accept")
    );

    // Trash asks first, and nobody can be asked here.
    env.run(&["download", "key-b"]).ok();
    let error = env.run(&["trash", "key-b"]).error();
    assert_eq!(error["code"], "usage");
    assert!(env.fake.state().trash_calls.is_empty());

    let done = env.run(&["trash", "--yes", "key-b", "key-t1"]).ok();
    assert_eq!(
        (&done[0]["trashed"], &done[0]["already"]),
        (&true.into(), &false.into())
    );
    assert_eq!((&done[1]["trashed"], &done[1]["already"]), (&true.into(), &true.into()));
    let calls = env.fake.state().trash_calls.clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].len(), 1, "only the item not yet in the trash was sent");
    assert!(!env.ids(&["list"]).contains(&"key-b".to_string()));
    assert!(env.ids(&["list", "--trashed"]).contains(&"key-b".to_string()));
    // The saved file stays.
    assert_eq!(env.files(&env.library()), ["2023/11/IMG_0002.HEIC"]);
    assert_eq!(env.run(&["trash", "--yes", "nope"]).error()["code"], "not_found");
}

#[test]
fn usage_errors_and_help_follow_the_contract() {
    let env = Env::new(Vec::new());
    assert_eq!(env.run(&["frobnicate"]).error()["code"], "usage");
    let help = env.run(&["--help"]);
    assert_eq!(help.code, 0);
    for command in [
        "status", "sync", "list", "info", "download", "upload", "trash", "config",
    ] {
        assert!(help.stdout.contains(command), "{command}");
    }
    // An empty library syncs to an empty catalog.
    let report = env.run(&["sync"]).ok();
    assert_eq!(report["items"], 0);
    assert_eq!(env.run(&["list", "--count"]).stdout.trim(), "0");
    assert_eq!(env.run(&["download", "--all"]).ok(), serde_json::json!([]));
}
