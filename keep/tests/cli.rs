//! The `google-keep` command against the stand-in server (`fake/`): what a
//! sync writes, sends and refuses, and the command line contract.
//!
//! Each test has its own server, home, keyring file, runtime directory and
//! folder, all in a temporary directory: nothing here reaches Google, the
//! real keyring or `~/Documents`.

mod fake;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use fake::{Fake, image, list_note, text_note};
use serde_json::{Value, json};

struct Env {
    dir: tempfile::TempDir,
    fake: Fake,
}

impl Env {
    fn new() -> Env {
        let env = Env {
            dir: tempfile::tempdir().unwrap(),
            fake: Fake::start(),
        };
        fs::create_dir_all(env.dir.path().join("run")).unwrap();
        env.sign_in("someone@example.com");
        env
    }

    fn sign_in(&self, email: &str) {
        let account = json!({"email": email, "master_token": "made-up-master", "android_id": "0123456789abcdef"});
        fs::write(self.dir.path().join("secret.json"), account.to_string()).unwrap();
    }

    fn sign_out(&self) {
        fs::remove_file(self.dir.path().join("secret.json")).unwrap();
    }

    fn folder(&self) -> PathBuf {
        self.dir.path().join("Keep")
    }

    fn state_dir(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_in(&self.folder(), args)
    }

    /// The command on another folder, with the same state.
    fn run_in(&self, folder: &Path, args: &[&str]) -> Output {
        let home = self.dir.path();
        Command::new(env!("CARGO_BIN_EXE_google-keep"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", home.join("home"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_RUNTIME_DIR", home.join("run"))
            .env("GOOGLE_SESSION_TEST_SECRET_FILE", home.join("secret.json"))
            .env("GOOGLE_SESSION_AUTH_URL", format!("{}/auth", self.fake.url))
            .env("GOOGLE_KEEP_API_URL", format!("{}/notes/v1/", self.fake.url))
            .arg("--dir")
            .arg(folder)
            .arg("--state-dir")
            .arg(self.state_dir())
            .args(args)
            .output()
            .unwrap()
    }

    /// `sync` with `flags`, which must succeed: its `data`.
    fn sync(&self, flags: &[&str]) -> Value {
        let out = self.run(&[&["sync"], flags].concat());
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        envelope(&out)["data"].clone()
    }

    /// A command that must fail: the error object on stderr.
    fn error(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty(), "a failure prints nothing on stdout");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(stderr.trim_end().lines().count(), 1, "one line: {stderr}");
        let v: Value = serde_json::from_str(&stderr).unwrap();
        assert_eq!(v["ok"], false);
        v["error"].clone()
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.folder().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn write(&self, path: &str, text: &str) {
        let file = self.folder().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    /// Every file under the folder, sorted; not the `.nosync` marker for
    /// Omacloud (`the_folder_is_marked_for_omacloud` checks it).
    fn files(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (dir, prefix) in [(self.folder(), ""), (self.folder().join("Archive"), "Archive/")] {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                if entry.file_type().unwrap().is_file() && entry.file_name() != ".nosync" {
                    out.push(format!("{prefix}{}", entry.file_name().to_string_lossy()));
                }
            }
        }
        out.sort();
        out
    }
}

fn envelope(out: &Output) -> Value {
    let v: Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
    assert_eq!(v["ok"], true);
    v
}

/// The `(action, path)` of each entry of `data[key]`, sorted.
fn listed(data: &Value, key: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = data[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["action"].as_str().unwrap().to_string(),
                c["path"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    out.sort();
    out
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(a, p)| (a.to_string(), p.to_string())).collect()
}

/// A made-up account: two notes, an archived one, a checklist, an untitled
/// note and one in the trash.
fn seed(fake: &Fake) {
    fake.add(text_note("n1", "Plan", "first line\nsecond line"));
    fake.add(vec![image("n1")]);
    let mut archived = text_note("n2", "Old ideas", "kept for later");
    archived[0]["isArchived"] = json!(true);
    fake.add(archived);
    fake.add(list_note(
        "l1",
        "Shopping",
        &[
            ("Oat milk", false, None),
            ("Rye bread", true, None),
            ("The dark one", false, Some(1)),
        ],
    ));
    fake.add(text_note("n3", "", "a thought without a title\nand more"));
    let mut trashed = text_note("n4", "Thrown away", "gone");
    trashed[0]["timestamps"]["trashed"] = json!("2026-03-01T00:00:00.000Z");
    fake.add(trashed);
}

const SEEDED: [&str; 4] = [
    "Archive/Old ideas.md",
    "Plan.md",
    "Shopping.md",
    "a thought without a title.md",
];

#[test]
fn a_first_sync_writes_one_file_per_note_and_a_second_does_nothing() {
    let env = Env::new();
    seed(&env.fake);
    let data = env.sync(&[]);
    assert_eq!(env.files(), SEEDED);
    assert_eq!(env.read("Plan.md"), "first line\nsecond line\n");
    assert_eq!(env.read("Archive/Old ideas.md"), "kept for later\n");
    assert_eq!(
        env.read("Shopping.md"),
        "- [ ] Oat milk\n- [x] Rye bread\n    - [ ] The dark one\n"
    );
    assert_eq!(data["notes"], 4);
    assert_eq!(data["changes"].as_array().unwrap().len(), 4);
    assert!(listed(&data, "changes").iter().all(|(action, _)| action == "download"));

    let data = env.sync(&[]);
    assert_eq!(data["changes"], json!([]));
    assert_eq!(env.files(), SEEDED);
    let requests = env.fake.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0].get("targetVersion").is_none(),
        "a first sync asks for everything"
    );
    assert!(
        requests[1]["targetVersion"].is_string(),
        "the next asks from where it was"
    );
    assert_eq!(env.fake.sent(), 0, "a sync with nothing to send sends no node");
    assert_eq!(requests[0]["requestHeader"]["clientPlatform"], "ANDROID");
}

#[test]
fn a_truncated_answer_is_followed_to_its_end() {
    let env = Env::new();
    seed(&env.fake);
    env.fake.set_page(3);
    env.sync(&[]);
    assert_eq!(env.files(), SEEDED);
    assert!(env.fake.requests().len() > 2);
}

#[test]
fn changes_made_in_keep_come_down() {
    let env = Env::new();
    seed(&env.fake);
    env.sync(&[]);

    env.fake.update("n1.text", |n| n["text"] = json!("rewritten in Keep"));
    env.fake.update("n2", |n| n["title"] = json!("Older ideas"));
    env.fake.update("l1", |n| n["isArchived"] = json!(true));
    env.fake
        .update("n3", |n| n["timestamps"]["trashed"] = json!("2026-04-01T00:00:00.000Z"));
    env.fake.add(text_note("n5", "Brand new", "hello"));
    let data = env.sync(&[]);
    assert_eq!(
        env.files(),
        [
            "Archive/Older ideas.md",
            "Archive/Shopping.md",
            "Brand new.md",
            "Plan.md"
        ]
    );
    assert_eq!(env.read("Plan.md"), "rewritten in Keep\n");
    assert_eq!(
        listed(&data, "changes"),
        pairs(&[
            ("download", "Brand new.md"),
            ("download", "Plan.md"),
            ("move", "Archive/Old ideas.md"),
            ("move", "Shopping.md"),
            ("remove", "a thought without a title.md"),
        ])
    );
    assert_eq!(env.fake.sent(), 0);
    assert_eq!(env.sync(&[])["changes"], json!([]));
}

#[test]
fn an_edited_file_is_sent_and_nothing_else_about_the_note_changes() {
    let env = Env::new();
    seed(&env.fake);
    env.sync(&[]);
    let before = env.fake.node("n1").unwrap();
    let text_before = env.fake.node("n1.text").unwrap();

    env.write("Plan.md", "first line\nsecond line\nand a third\n");
    let data = env.sync(&[]);
    assert_eq!(listed(&data, "changes"), pairs(&[("upload", "Plan.md")]));

    let request = env.fake.requests().pop().unwrap();
    let sent: Vec<&str> = request["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(sent, ["n1", "n1.text"], "the note and its text; never the image");
    assert_eq!(request["nodes"][0]["baseVersion"], before["baseVersion"]);
    assert_eq!(request["nodes"][1]["baseVersion"], text_before["baseVersion"]);
    assert_eq!(request["nodes"][1]["serverId"], text_before["serverId"]);

    let after = env.fake.node("n1").unwrap();
    assert_eq!(
        env.fake.node("n1.text").unwrap()["text"],
        "first line\nsecond line\nand a third"
    );
    for kept in [
        "color",
        "isPinned",
        "isArchived",
        "labelIds",
        "roleInfo",
        "reminders",
        "someFutureField",
        "baseNoteRevision",
        "moved",
        "representation",
        "lastModifierEmail",
        "xplatModel",
        "title",
        "nodeSettings",
        "annotationsGroup",
        "sortValue",
        "serverId",
    ] {
        assert_eq!(after[kept], before[kept], "{kept}");
    }
    assert_eq!(after["timestamps"]["created"], before["timestamps"]["created"]);
    assert_ne!(after["timestamps"]["updated"], before["timestamps"]["updated"]);
    assert!(env.fake.node("n1.image").is_some());

    // In step again: nothing more to send, and the file is as it was left.
    let sent = env.fake.sent();
    assert_eq!(env.sync(&[])["changes"], json!([]));
    assert_eq!(env.fake.sent(), sent);
    assert_eq!(env.read("Plan.md"), "first line\nsecond line\nand a third\n");
}

#[test]
fn an_edited_checklist_ticks_adds_and_removes_items() {
    let env = Env::new();
    seed(&env.fake);
    env.sync(&[]);
    env.write(
        "Shopping.md",
        "- [x] Oat milk\n- [ ] Butter\n- [x] Rye bread\n    - [ ] The dark one\n    - [ ] Sliced\n",
    );
    env.sync(&[]);
    let items = env.fake.items("l1");
    let shown: Vec<(&str, bool)> = items
        .iter()
        .map(|n| (n["text"].as_str().unwrap(), n["checked"].as_bool().unwrap()))
        .collect();
    assert_eq!(
        shown,
        [
            ("Oat milk", true),
            ("Butter", false),
            ("Rye bread", true),
            ("The dark one", false),
            ("Sliced", false)
        ]
    );
    assert_eq!(items[0]["id"], "l1.0");
    assert_eq!(items[0]["itemFutureField"], 7);
    assert_eq!(items[4]["superListItemId"], "l1.1");
    assert_eq!(items[4]["parentServerId"], env.fake.node("l1").unwrap()["serverId"]);

    env.write("Shopping.md", "- [x] Oat milk\n- [x] Rye bread\n");
    env.sync(&[]);
    assert_eq!(env.fake.items("l1").len(), 2);
    assert_eq!(env.sync(&[])["changes"], json!([]));
    assert_eq!(env.read("Shopping.md"), "- [x] Oat milk\n- [x] Rye bread\n");
}

#[test]
fn a_new_file_becomes_a_note_once() {
    let env = Env::new();
    seed(&env.fake);
    env.sync(&[]);
    env.write("Trip.md", "pack the tent\n");
    env.write("Archive/Chores.md", "- [ ] Sweep\n- [x] Dust\n");
    let data = env.sync(&[]);
    assert_eq!(
        listed(&data, "changes"),
        pairs(&[("create", "Archive/Chores.md"), ("create", "Trip.md")])
    );
    assert_eq!(data["notes"], 6);

    let trip = env.fake.titled("Trip");
    assert_eq!(trip.len(), 1);
    assert_eq!(trip[0]["type"], "NOTE");
    assert_eq!(trip[0]["parentId"], "root");
    assert_eq!(trip[0]["isArchived"], false);
    let text = env.fake.items(trip[0]["id"].as_str().unwrap());
    assert_eq!(text.len(), 1);
    assert_eq!(text[0]["text"], "pack the tent");

    let chores = env.fake.titled("Chores");
    assert_eq!(chores[0]["type"], "LIST");
    assert_eq!(chores[0]["isArchived"], true);
    let items = env.fake.items(chores[0]["id"].as_str().unwrap());
    assert_eq!(items.len(), 2);
    assert_eq!(
        (&items[1]["text"], &items[1]["checked"]),
        (&json!("Dust"), &json!(true))
    );

    let sent = env.fake.sent();
    assert_eq!(env.sync(&[])["changes"], json!([]));
    assert_eq!(env.fake.sent(), sent);
    assert_eq!(env.fake.titled("Trip").len(), 1, "not made twice");

    // An edit to the new file is an edit of the new note.
    env.write("Trip.md", "pack the tent\nand the stove\n");
    env.sync(&[]);
    assert_eq!(env.fake.titled("Trip").len(), 1);
    let id = env.fake.titled("Trip")[0]["id"].as_str().unwrap().to_string();
    assert_eq!(env.fake.items(&id)[0]["text"], "pack the tent\nand the stove");
}

#[test]
fn a_removed_file_trashes_its_note_and_never_deletes_it() {
    let env = Env::new();
    seed(&env.fake);
    env.sync(&[]);
    fs::remove_file(env.folder().join("Plan.md")).unwrap();
    let data = env.sync(&[]);
    assert_eq!(listed(&data, "changes"), pairs(&[("trash", "Plan.md")]));
    let note = env.fake.node("n1").unwrap();
    assert_eq!(note["parentId"], "root", "still there: trashed, not deleted");
    assert!(!note["timestamps"]["trashed"].as_str().unwrap().starts_with("1970"));
    assert!(note["timestamps"].get("deleted").is_none());
    assert_eq!(note["color"], "TEAL");
    assert_eq!(env.fake.node("n1.text").unwrap()["text"], "first line\nsecond line");
    assert_eq!(data["notes"], 3);
    assert_eq!(env.sync(&[])["changes"], json!([]));
    assert!(!env.folder().join("Plan.md").exists());
}

#[test]
fn a_renamed_file_retitles_and_a_moved_one_archives() {
    let env = Env::new();
    seed(&env.fake);
    env.sync(&[]);
    fs::rename(env.folder().join("Plan.md"), env.folder().join("Plan for May.md")).unwrap();
    fs::rename(
        env.folder().join("Shopping.md"),
        env.folder().join("Archive/Shopping.md"),
    )
    .unwrap();
    env.sync(&[]);
    assert_eq!(env.fake.node("n1").unwrap()["title"], "Plan for May");
    assert_eq!(env.fake.node("n1").unwrap()["isArchived"], false);
    assert_eq!(env.fake.node("l1").unwrap()["isArchived"], true);
    assert_eq!(env.fake.node("l1").unwrap()["title"], "Shopping");
    assert_eq!(env.fake.nodes().len(), 13, "no note was made or removed for it");
    assert_eq!(env.sync(&[])["changes"], json!([]));
}

#[test]
fn both_sides_edited_keeps_both() {
    let env = Env::new();
    seed(&env.fake);
    env.sync(&[]);
    env.write("Plan.md", "my version\n");
    env.fake.update("n1.text", |n| n["text"] = json!("their version"));
    let data = env.sync(&[]);

    assert_eq!(env.read("Plan.md"), "their version\n");
    let copies: Vec<String> = env
        .files()
        .into_iter()
        .filter(|f| f.starts_with("Plan (conflicted copy "))
        .collect();
    assert_eq!(copies.len(), 1, "{:?}", env.files());
    assert_eq!(env.read(&copies[0]), "my version\n");
    assert_eq!(env.fake.node("n1.text").unwrap()["text"], "their version");

    // The copy is a note of its own, made in the same sync.
    let title = copies[0].strip_suffix(".md").unwrap();
    let copy = env.fake.titled(title);
    assert_eq!(copy.len(), 1);
    assert_eq!(env.fake.items(copy[0]["id"].as_str().unwrap())[0]["text"], "my version");
    let actions: Vec<String> = listed(&data, "changes").into_iter().map(|(a, _)| a).collect();
    assert_eq!(actions, ["conflict", "create", "download"]);
    assert_eq!(env.sync(&[])["changes"], json!([]));
}

#[test]
fn download_only_never_sends_a_node() {
    let env = Env::new();
    seed(&env.fake);
    env.sync(&["--download-only"]);
    assert_eq!(env.files(), SEEDED);

    env.write("Plan.md", "edited here\n");
    env.write("New.md", "made here\n");
    fs::remove_file(env.folder().join("Shopping.md")).unwrap();
    env.fake.update("n2.text", |n| n["text"] = json!("changed in Keep"));
    let data = env.sync(&["--download-only"]);

    assert_eq!(env.fake.sent(), 0);
    assert!(
        env.fake
            .requests()
            .iter()
            .all(|r| r["nodes"].as_array().unwrap().is_empty())
    );
    assert_eq!(data["download_only"], true);
    assert_eq!(listed(&data, "changes"), pairs(&[("download", "Archive/Old ideas.md")]));
    assert_eq!(
        listed(&data, "pending"),
        pairs(&[("create", "New.md"), ("trash", "Shopping.md"), ("upload", "Plan.md")])
    );
    assert_eq!(env.read("Archive/Old ideas.md"), "changed in Keep\n");
    assert_eq!(
        env.read("Plan.md"),
        "edited here\n",
        "a pending edit is not written over"
    );
    assert!(env.fake.titled("New").is_empty());

    // Still pending the next time, and sent by a sync that sends.
    let again = env.sync(&["--download-only"]);
    assert_eq!(again["pending"].as_array().unwrap().len(), 3);
    assert_eq!(again["changes"], json!([]));
    let data = env.sync(&[]);
    assert_eq!(
        listed(&data, "changes"),
        pairs(&[("create", "New.md"), ("trash", "Shopping.md"), ("upload", "Plan.md")])
    );
    assert_eq!(env.fake.node("n1.text").unwrap()["text"], "edited here");
}

#[test]
fn a_dry_run_says_what_a_sync_would_do_and_does_nothing() {
    let env = Env::new();
    seed(&env.fake);
    let data = env.sync(&["--dry-run"]);
    assert_eq!(data["dry_run"], true);
    assert_eq!(data["changes"].as_array().unwrap().len(), 4);
    assert!(!env.folder().exists());
    assert!(!env.state_dir().join("state.json").exists());

    env.sync(&[]);
    env.write("Plan.md", "edited\n");
    env.write("New.md", "new\n");
    fs::remove_file(env.folder().join("Shopping.md")).unwrap();
    env.fake.update("n2.text", |n| n["text"] = json!("changed in Keep"));
    let state = fs::read(env.state_dir().join("state.json")).unwrap();
    let data = env.sync(&["--dry-run"]);
    assert_eq!(
        listed(&data, "changes"),
        pairs(&[
            ("create", "New.md"),
            ("download", "Archive/Old ideas.md"),
            ("trash", "Shopping.md"),
            ("upload", "Plan.md"),
        ])
    );
    assert_eq!(env.fake.sent(), 0);
    assert_eq!(env.read("Archive/Old ideas.md"), "kept for later\n");
    assert_eq!(fs::read(env.state_dir().join("state.json")).unwrap(), state);
}

#[test]
fn removing_most_of_the_folder_needs_yes() {
    let env = Env::new();
    for n in 0..6 {
        env.fake.add(text_note(
            &format!("m{n}"),
            &format!("Note {n}"),
            &format!("text number {n}"),
        ));
    }
    env.sync(&[]);
    for n in 0..5 {
        fs::remove_file(env.folder().join(format!("Note {n}.md"))).unwrap();
    }
    let error = env.error(&["sync"]);
    assert_eq!(error["code"], "too_many_deletions");
    assert!(error["hint"].as_str().unwrap().contains("--yes"));
    assert_eq!(env.fake.sent(), 0);

    // A dry run is how the removals are looked at.
    let data = env.sync(&["--dry-run"]);
    assert_eq!(data["changes"].as_array().unwrap().len(), 5);
    assert_eq!(data["warnings"].as_array().unwrap().len(), 1);

    let data = env.sync(&["--yes"]);
    assert_eq!(data["changes"].as_array().unwrap().len(), 5);
    for n in 0..5 {
        let note = env.fake.node(&format!("m{n}")).unwrap();
        assert!(!note["timestamps"]["trashed"].as_str().unwrap().starts_with("1970"));
    }
    assert!(
        env.fake.node("m5").unwrap()["timestamps"]["trashed"]
            .as_str()
            .unwrap()
            .starts_with("1970")
    );
}

#[test]
fn a_missing_folder_is_not_an_emptied_one() {
    let env = Env::new();
    seed(&env.fake);
    env.sync(&[]);
    fs::rename(env.folder(), env.dir.path().join("elsewhere")).unwrap();
    assert_eq!(env.error(&["sync"])["code"], "folder_missing");
    assert_eq!(env.error(&["sync", "--yes"])["code"], "folder_missing");
    assert_eq!(env.fake.sent(), 0);
}

#[test]
fn an_emptied_file_is_held_back_until_yes() {
    let env = Env::new();
    seed(&env.fake);
    env.sync(&[]);
    env.write("Plan.md", "");
    let out = env.run(&["sync"]);
    assert_eq!(out.status.code(), Some(1), "held changes need attention");
    let data = envelope(&out)["data"].clone();
    assert_eq!(listed(&data, "held"), pairs(&[("upload", "Plan.md")]));
    assert_eq!(data["changes"], json!([]));
    assert_eq!(env.fake.sent(), 0);
    assert_eq!(env.read("Plan.md"), "", "the file is left as it is");
    assert_eq!(env.fake.node("n1.text").unwrap()["text"], "first line\nsecond line");

    env.sync(&["--yes"]);
    assert_eq!(env.fake.node("n1.text").unwrap()["text"], "");
}

#[test]
fn a_folder_whose_state_was_lost_is_taken_up_again() {
    let env = Env::new();
    seed(&env.fake);
    env.sync(&[]);
    fs::remove_dir_all(env.state_dir()).unwrap();
    let data = env.sync(&[]);
    assert_eq!(data["changes"], json!([]));
    assert_eq!(data["notes"], 4);
    assert_eq!(env.files(), SEEDED);
    assert_eq!(env.fake.sent(), 0);
}

#[test]
fn the_folder_is_marked_for_omacloud() {
    let env = Env::new();
    seed(&env.fake);
    let marker = env.folder().join(".nosync");

    // A dry run writes nothing, the folder included.
    env.sync(&["--dry-run"]);
    assert!(!env.folder().exists());

    env.sync(&[]);
    assert!(marker.is_file(), "a new folder carries the marker");
    assert_eq!(fs::read(&marker).unwrap(), b"");

    // A folder from before the marker gets one from its next sync, and the
    // marker is neither a note nor something to report.
    fs::remove_file(&marker).unwrap();
    env.sync(&["--dry-run"]);
    assert!(!marker.exists());
    let data = env.sync(&[]);
    assert!(marker.is_file());
    assert_eq!(data["changes"], json!([]));
    assert_eq!(data["not_synced"], json!([]));
    assert_eq!(env.fake.sent(), 0);
    assert!(!env.folder().join("Archive/.nosync").exists());

    // A marker that cannot be written is a warning, not a failed sync.
    use std::os::unix::fs::PermissionsExt;
    fs::remove_file(&marker).unwrap();
    fs::set_permissions(env.folder(), fs::Permissions::from_mode(0o555)).unwrap();
    let out = env.run(&["sync"]);
    fs::set_permissions(env.folder(), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(envelope(&out)["data"]["changes"], json!([]));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("warning: could not mark"), "{stderr}");
    assert!(!marker.exists());
}

#[test]
fn what_is_not_a_note_is_named_and_left_alone() {
    let env = Env::new();
    seed(&env.fake);
    env.sync(&[]);
    env.write("picture.png", "not really a picture");
    fs::create_dir_all(env.folder().join("Projects")).unwrap();
    env.write("Projects/Deep.md", "too deep\n");
    let data = env.sync(&[]);
    let named: Vec<&str> = data["not_synced"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["path"].as_str().unwrap())
        .collect();
    assert_eq!(named, ["Projects", "picture.png"]);
    assert_eq!(data["changes"], json!([]));
    assert_eq!(env.fake.sent(), 0);
}

#[test]
fn an_access_token_that_ended_early_is_renewed_once() {
    let env = Env::new();
    seed(&env.fake);
    env.sync(&[]);
    env.fake.expire_token();
    env.fake.add(text_note("n9", "Later", "after the token ended"));
    let data = env.sync(&[]);
    assert_eq!(listed(&data, "changes"), pairs(&[("download", "Later.md")]));
}

#[test]
fn signed_out_is_one_json_line_on_stderr_and_exit_1() {
    let env = Env::new();
    seed(&env.fake);
    env.sign_out();
    for args in [&["sync"][..], &["sync", "--download-only"], &["sync", "--dry-run"]] {
        let error = env.error(args);
        assert_eq!(error["code"], "sign_in_required");
        assert!(error["hint"].as_str().unwrap().contains("google-session sign-in"));
    }
    assert!(env.fake.requests().is_empty());
    assert!(!env.folder().exists());
}

#[test]
fn a_state_of_another_account_or_folder_is_refused() {
    let env = Env::new();
    seed(&env.fake);
    env.sync(&[]);
    env.sign_in("another@example.com");
    assert_eq!(env.error(&["sync"])["code"], "other_account");
    env.sign_in("someone@example.com");

    let other = env.dir.path().join("Other");
    let out = env.run_in(&other, &["sync"]);
    assert_eq!(out.status.code(), Some(1));
    let error: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(error["error"]["code"], "other_folder");
    assert!(!other.exists());
}

#[test]
fn the_command_line_contract_holds() {
    let env = Env::new();
    seed(&env.fake);

    // Piped, a result is the envelope and nothing else.
    let out = env.run(&["sync"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let v = envelope(&out);
    let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["data", "ok", "summary"]);
    assert_eq!(envelope(&env.run(&["--json", "sync"]))["data"]["changes"], json!([]));
    assert_eq!(v["summary"], "4 changes made");
    for key in [
        "folder",
        "dry_run",
        "download_only",
        "notes",
        "changes",
        "pending",
        "held",
        "problems",
        "not_synced",
        "warnings",
    ] {
        assert!(v["data"].get(key).is_some(), "{key}");
    }

    env.fake.add(text_note("n7", "One more", "x"));
    let out = env.run(&["sync", "--count"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "1");
    env.fake.add(text_note("n8", "And another", "y"));
    let out = env.run(&["sync", "--ids-only"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "download And another.md");
    let out = env.run(&["sync", "--quiet"]);
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(data["changes"], json!([]));

    // A usage error is the error object too, with code `usage`.
    let error = env.error(&["sync", "--no-such-flag"]);
    assert_eq!(error["code"], "usage");
    assert!(error["message"].is_string() && error["hint"].is_string());
    assert_eq!(env.error(&["start"])["code"], "usage", "--dir does not apply to start");

    // Text mode: error:/hint: lines on stderr, nothing on stdout.
    env.sign_out();
    let out = env.run(&["--styled", "sync"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.starts_with("error: ") && stderr.contains("\nhint: "), "{stderr}");
}

#[test]
fn status_says_where_the_sync_stands() {
    let env = Env::new();
    seed(&env.fake);
    let out = env.run(&["status"]);
    assert_eq!(out.status.code(), Some(0));
    let data = envelope(&out)["data"].clone();
    assert_eq!(data["signed_in"], true);
    assert_eq!(data["notes"], 0);
    assert_eq!(data["last_sync"], Value::Null);
    assert_eq!(data["problem"], Value::Null);
    assert_eq!(data["folder"], env.folder().to_str().unwrap());
    assert!(data["sync"] == "on" || data["sync"] == "off");
    assert!(data["starts_at_login"].is_boolean());

    env.sync(&[]);
    let data = envelope(&env.run(&["status"]))["data"].clone();
    assert_eq!(data["notes"], 4);
    assert!(data["last_sync"].as_str().unwrap().ends_with('Z'));

    // A failed sync is remembered, and cleared by the next good one.
    fs::rename(env.folder(), env.dir.path().join("elsewhere")).unwrap();
    env.error(&["sync"]);
    let data = envelope(&env.run(&["status"]))["data"].clone();
    assert_eq!(data["problem"]["code"], "folder_missing");
    fs::rename(env.dir.path().join("elsewhere"), env.folder()).unwrap();
    env.sync(&[]);
    assert_eq!(envelope(&env.run(&["status"]))["data"]["problem"], Value::Null);

    // Signed out: the status all the same, and exit 1.
    env.sign_out();
    let out = env.run(&["status"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(envelope(&out)["data"]["signed_in"], false);
}
