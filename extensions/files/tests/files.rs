//! What the page can and can't do with a config folder, asked the way the page asks.

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use irori_engine_files::kept::Store;
use irori_engine_files::root::{LARGEST, Root};
use irori_engine_files::{Files, PART};
use irori_protocol::engine::Caller;
use serde_json::{Value, json};

/// A flow Automations can read, in the file its ID asks for.
const FLOW: &str = include_str!("../../../fixtures/types/flow/valid/hallway.json");
const FLOW_FILE: &str = "flows/hallway_motion_light.json";

const SECRET: &str = "[made_up]\npassword = \"not-a-real-one\"\n";

struct Home {
    dir: tempfile::TempDir,
    files: Files,
}

impl Home {
    /// A made-up home: `config/` with a few files, `data/` beside it.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("a folder");
        let config = dir.path().join("config");
        for folder in [
            "config/flows",
            "config/dashboards/hall",
            "config/notes",
            "data/own",
        ] {
            fs::create_dir_all(dir.path().join(folder)).expect("a folder");
        }
        for (path, text) in [
            ("areas.toml", "[areas.hall]\nname = \"Hall\"\n"),
            ("irori.toml", "[server]\n"),
            ("secrets.toml", SECRET),
            (FLOW_FILE, FLOW),
            ("dashboards/hall/index.html", "<p>"),
            ("notes/a.txt", "one"),
            (".gitignore", "secrets.toml\n"),
        ] {
            fs::write(config.join(path), text).expect("a file");
        }
        fs::write(dir.path().join("data/setup.code"), "made-up").expect("a file");
        let root = Root::open(&config, Some(&dir.path().join("data"))).expect("the folder");
        let kept = Store::open(&dir.path().join("data/own")).expect("the store");
        Self {
            dir,
            files: Files::new(root, kept),
        }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.dir.path().join("config").join(path)
    }

    fn ask(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.files.answer(&Caller::owner(), method, params)
    }

    fn read(&mut self, path: &str) -> Result<Value, String> {
        self.ask("files.read", json!({ "path": path }))
    }

    fn save(&mut self, path: &str, text: &str, hash: Option<&Value>) -> Result<Value, String> {
        self.ask(
            "files.save",
            json!({ "path": path, "text": text, "hash": hash }),
        )
    }

    fn names(&mut self, path: &str) -> Vec<String> {
        let listing = self
            .ask("files.list", json!({ "path": path }))
            .expect("a list");
        let entries = listing["entries"].as_array().expect("entries");
        entries
            .iter()
            .map(|entry| entry["name"].as_str().expect("a name").to_owned())
            .collect()
    }

    /// Everything that reads or changes `path`, each of which has to be refused.
    fn refuses_all(&mut self, path: &str) {
        for method in ["files.read", "files.versions", "files.delete"] {
            let answer = self.ask(method, json!({ "path": path }));
            assert!(answer.is_err(), "{method} {path}: {answer:?}");
        }
        let answers = [
            self.ask("files.download", json!({ "path": path, "offset": 0 })),
            self.save(path, "x = 1", None),
            self.save(path, "x = 1", Some(&json!("00"))),
            self.ask("files.rename", json!({ "path": path, "to": "mine.txt" })),
            self.ask("files.upload_begin", json!({ "path": path, "size": 1 })),
        ];
        for answer in answers {
            assert!(answer.is_err(), "{path}: {answer:?}");
        }
    }

    fn upload(&mut self, path: &str, bytes: &[u8], replace: bool) -> Result<Value, String> {
        let begun = self.ask(
            "files.upload_begin",
            json!({ "path": path, "size": bytes.len() }),
        )?;
        let id = &begun["id"];
        for (nth, part) in bytes.chunks(PART as usize).enumerate() {
            self.ask(
                "files.upload_part",
                json!({ "id": id, "offset": nth as u64 * PART, "data": BASE64.encode(part) }),
            )?;
        }
        self.ask(
            "files.upload",
            json!({ "id": id, "path": path, "replace": replace }),
        )
    }
}

fn text(path: &Path) -> String {
    fs::read_to_string(path).expect("a file")
}

#[test]
fn only_an_owner_is_answered() {
    let mut home = Home::new();
    let regular = Caller {
        user: Some("leo".parse().expect("a user id")),
        owner: false,
    };
    let answer = home
        .files
        .answer(&regular, "files.list", json!({ "path": "" }));
    assert!(answer.is_err());
}

#[test]
fn the_list_says_what_may_be_done_and_leaves_out_hidden_files_and_links() {
    let mut home = Home::new();
    symlink("areas.toml", home.at("link.toml")).expect("a link");
    let listing = home
        .ask("files.list", json!({ "path": "" }))
        .expect("a list");
    let said: Vec<(&str, &str)> = listing["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|e| {
            (
                e["name"].as_str().expect("a name"),
                e["access"].as_str().expect("access"),
            )
        })
        .collect();
    assert_eq!(
        said,
        [
            ("dashboards", "edit"),
            ("flows", "edit"),
            ("notes", "full"),
            ("areas.toml", "edit"),
            ("irori.toml", "view"),
            ("secrets.toml", "locked"),
        ]
    );
    let dashboards = home
        .ask("files.list", json!({ "path": "dashboards" }))
        .expect("a list");
    assert_eq!(dashboards["writable"], false);
}

#[test]
fn the_secrets_file_is_out_of_reach_by_every_name() {
    let mut home = Home::new();
    fs::hard_link(home.at("secrets.toml"), home.at("notes/hard.txt")).expect("a hard link");
    fs::copy(home.at("secrets.toml"), home.at("notes/copy.txt")).expect("a copy");
    symlink("../secrets.toml", home.at("notes/soft.txt")).expect("a link");
    for path in [
        "secrets.toml",
        "SECRETS.toml",
        "\u{17f}ecrets.toml",
        "notes/hard.txt",
        "notes/copy.txt",
        "notes/soft.txt",
        "secrets.toml.writing",
    ] {
        home.refuses_all(path);
    }
    // Nor can something else take its name, or a copy be put in.
    for to in ["secrets.toml", "Secrets.toml", "my-secrets.txt"] {
        let answer = home.ask("files.rename", json!({ "path": "notes/a.txt", "to": to }));
        assert!(answer.is_err(), "{to}");
    }
    assert!(home.save("notes/b.txt", SECRET, None).is_err());
    assert!(
        home.upload("notes/b.txt", SECRET.as_bytes(), false)
            .is_err()
    );
    // A folder that holds a locked file keeps its name.
    assert!(
        home.ask("files.rename", json!({ "path": "notes", "to": "old" }))
            .is_err()
    );
    assert_eq!(text(&home.at("secrets.toml")), SECRET);
}

#[test]
fn a_secrets_file_that_is_a_link_locks_the_file_it_leads_to() {
    let mut home = Home::new();
    fs::rename(home.at("secrets.toml"), home.at("notes/real.txt")).expect("moved");
    symlink("notes/real.txt", home.at("secrets.toml")).expect("a link");
    home.refuses_all("notes/real.txt");
}

#[test]
fn no_path_or_link_leads_out_of_the_folder() {
    let mut home = Home::new();
    let outside = home.dir.path().join("data");
    symlink(&outside, home.at("notes/out")).expect("a link to a folder");
    symlink(outside.join("setup.code"), home.at("notes/code.txt")).expect("a link to a file");
    symlink(outside.join("made.txt"), home.at("notes/dangling.txt")).expect("a dangling link");
    for path in [
        "../data/setup.code",
        "notes/../../data/setup.code",
        "/etc/hosts",
        "notes/out/setup.code",
        "notes/code.txt",
        "notes/dangling.txt",
        ".gitignore",
        "",
    ] {
        home.refuses_all(path);
    }
    for path in ["..", "notes/out", "notes/.."] {
        assert!(
            home.ask("files.list", json!({ "path": path })).is_err(),
            "{path}"
        );
        assert!(
            home.ask("files.delete", json!({ "path": path })).is_err(),
            "{path}"
        );
    }
    assert!(
        home.ask("files.make_folder", json!({ "path": "notes/out/new" }))
            .is_err()
    );
    assert!(!outside.join("made.txt").exists() && !outside.join("new").exists());
    assert_eq!(text(&outside.join("setup.code")), "made-up");
}

#[test]
fn a_data_folder_inside_the_config_folder_is_not_there() {
    let dir = tempfile::tempdir().expect("a folder");
    let data = dir.path().join("state");
    fs::create_dir_all(data.join("own")).expect("a folder");
    fs::write(data.join("setup.code"), "made-up").expect("a file");
    let kept = || Store::open(&data.join("own")).expect("the store");
    let root = Root::open(dir.path(), Some(&data)).expect("the folder");
    let mut files = Files::new(root, kept());
    let mut ask =
        |method: &str, path: &str| files.answer(&Caller::owner(), method, json!({ "path": path }));
    assert_eq!(ask("files.list", "").expect("a list")["entries"], json!([]));
    assert!(ask("files.list", "state").is_err());
    assert!(ask("files.read", "state/setup.code").is_err());
    assert!(Root::open(&data, Some(&data)).is_err());
}

#[test]
fn a_folder_on_the_way_to_the_data_folder_keeps_its_name() {
    let dir = tempfile::tempdir().expect("a folder");
    let config = dir.path().join("config");
    // Straight in a folder, in a hidden one, through a link in it, and through a link that leads
    // to another one in it.
    for (nth, data) in [
        "state/irori",
        "state/.deep/irori",
        "state/link/irori",
        "to-link/irori",
        "to-dots/irori",
    ]
    .iter()
    .enumerate()
    {
        let elsewhere = dir.path().join(format!("elsewhere{nth}"));
        fs::create_dir_all(config.join("state")).expect("a folder");
        if data.contains("link") {
            fs::create_dir_all(&elsewhere).expect("a folder");
            symlink(&elsewhere, config.join("state/link")).expect("a link");
            symlink("state/link", config.join("to-link")).expect("a link");
        }
        if data.contains("dots") {
            fs::create_dir(config.join("state/in")).expect("a folder");
            symlink("state/in/../in", config.join("to-dots")).expect("a link");
        }
        let data = config.join(data);
        fs::create_dir_all(data.join("own")).expect("a folder");
        let kept = Store::open(&data.join("own")).expect("the store");
        let root = Root::open(&config, Some(&data)).expect("the folder");
        let mut files = Files::new(root, kept);
        let mut ask = |method: &str, params: Value| files.answer(&Caller::owner(), method, params);
        let listing = ask("files.list", json!({ "path": "" })).expect("a list");
        assert_eq!(listing["entries"][0]["access"], "edit", "{data:?}");
        let renamed = ask("files.rename", json!({ "path": "state", "to": "old" }));
        assert!(renamed.is_err(), "{data:?}");
        assert!(ask("files.delete", json!({ "path": "state" })).is_err());
        assert!(data.join("own").is_dir());
        // Another folder beside it is as free as ever.
        ask("files.make_folder", json!({ "path": "other" })).expect("made");
        ask("files.rename", json!({ "path": "other", "to": "mine" })).expect("renamed");
        fs::remove_dir_all(&config).expect("removed");
    }
}

#[test]
fn a_folder_cant_take_the_name_of_one_of_iroris_files() {
    let mut home = Home::new();
    fs::remove_file(home.at("areas.toml")).expect("removed");
    for path in ["areas.toml", "Users.toml", "backup.toml", "flows/new.json"] {
        let answer = home.ask("files.make_folder", json!({ "path": path }));
        assert!(answer.is_err(), "{path}");
    }
    let answer = home.ask(
        "files.rename",
        json!({ "path": "notes", "to": "areas.toml" }),
    );
    assert!(answer.is_err());
    // Nor a file the name of one of its folders.
    assert!(home.save("extensions", "x", None).is_err());
    home.ask("files.make_folder", json!({ "path": "extensions" }))
        .expect("made");
    // One made another way can be put right here.
    fs::create_dir(home.at("areas.toml")).expect("made");
    home.ask("files.delete", json!({ "path": "areas.toml" }))
        .expect("deleted");
}

#[test]
fn only_a_flow_file_that_automations_cant_read_can_be_removed() {
    let mut home = Home::new();
    assert_eq!(home.read(FLOW_FILE).expect("it opens")["access"], "edit");
    home.save("flows/My flow.json", "{}\n", None)
        .expect("saved");
    // The same flow under a name that isn't its ID can't be read either.
    fs::write(home.at("flows/copy.json"), FLOW).expect("a file");
    for path in ["flows/My flow.json", "flows/copy.json"] {
        assert_eq!(home.read(path).expect("it opens")["access"], "full");
        home.ask("files.delete", json!({ "path": path }))
            .expect("deleted");
    }
    // Or it is given the right name, after which it stays.
    fs::rename(home.at(FLOW_FILE), home.at("flows/Hallway.json")).expect("moved");
    home.ask(
        "files.rename",
        json!({ "path": "flows/Hallway.json", "to": "hallway_motion_light.json" }),
    )
    .expect("renamed");
    let answer = home.ask("files.delete", json!({ "path": FLOW_FILE }));
    assert!(answer.is_err());
    // Another file doesn't become a flow by a rename.
    home.save("flows/notes.txt", "x", None).expect("saved");
    let answer = home.ask(
        "files.rename",
        json!({ "path": "flows/notes.txt", "to": "notes.json" }),
    );
    assert!(answer.is_err());
}

#[test]
fn a_file_comes_back_from_the_bin_with_its_permissions() {
    let mut home = Home::new();
    let file = home.at("notes/a.txt");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).expect("permissions");
    home.ask("files.delete", json!({ "path": "notes/a.txt" }))
        .expect("deleted");
    let bin = home.ask("files.bin", json!({})).expect("the bin");
    let id = &bin["deleted"][0]["id"];
    home.ask("files.restore", json!({ "id": id, "path": "notes/a.txt" }))
        .expect("restored");
    let mode = fs::metadata(&file).expect("the file").permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_file_that_changes_while_it_is_deleted_stays() {
    let home = Home::new();
    let root = Root::open(&home.at(""), None).expect("the folder");
    let parts = ["notes".to_owned(), "a.txt".to_owned()];
    let read = root.file(&parts).expect("the file");
    fs::write(home.at("notes/a.txt"), "by another program").expect("written");
    assert!(root.delete_file(&parts, &read).is_err());
    assert_eq!(text(&home.at("notes/a.txt")), "by another program");
    let read = root.file(&parts).expect("the file");
    root.delete_file(&parts, &read).expect("deleted");
    assert!(!home.at("notes/a.txt").exists());
}

#[test]
fn a_named_pipe_does_not_hold_the_extension_up() {
    let mut home = Home::new();
    let pipe = home.at("notes/pipe.txt");
    let made = std::process::Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .expect("mkfifo");
    assert!(made.success());
    assert_eq!(home.names("notes"), ["a.txt"]);
    home.refuses_all("notes/pipe.txt");
}

#[test]
fn a_save_keeps_the_version_before_it_and_the_files_permissions() {
    let mut home = Home::new();
    let file = home.at("areas.toml");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).expect("permissions");
    let first = home.read("areas.toml").expect("the file");
    let changed = "[areas.hall]\nname = \"Entrance\"\n";
    let saved = home
        .save("areas.toml", changed, Some(&first["hash"]))
        .expect("saved");
    assert_eq!(text(&file), changed);
    assert_eq!(
        fs::metadata(&file).expect("the file").permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(
        home.read("areas.toml").expect("the file")["hash"],
        saved["hash"]
    );

    let versions = home
        .ask("files.versions", json!({ "path": "areas.toml" }))
        .expect("versions");
    let id = &versions["versions"][0]["id"];
    let kept = home
        .ask("files.kept", json!({ "id": id }))
        .expect("the version");
    assert_eq!(kept["text"], first["text"]);
    home.ask("files.restore", json!({ "id": id, "path": "areas.toml" }))
        .expect("restored");
    assert_eq!(
        home.read("areas.toml").expect("the file")["text"],
        first["text"]
    );
    // Restoring can be undone too.
    let versions = home
        .ask("files.versions", json!({ "path": "areas.toml" }))
        .expect("versions");
    assert_eq!(versions["versions"].as_array().map(Vec::len), Some(2));
    // Nothing is left beside the file.
    let left = fs::read_dir(home.at("")).expect("the folder").flatten();
    let left = left.filter(|e| e.file_name().to_string_lossy().ends_with(".irori-files"));
    assert_eq!(left.count(), 0);
}

#[test]
fn a_file_that_changed_meanwhile_is_not_overwritten() {
    let mut home = Home::new();
    let opened = home.read("areas.toml").expect("the file");
    fs::write(home.at("areas.toml"), "# by Irori\n").expect("written");
    let error = home
        .save("areas.toml", "# mine\n", Some(&opened["hash"]))
        .expect_err("refused");
    assert!(error.starts_with("changed:"), "{error}");
    assert_eq!(text(&home.at("areas.toml")), "# by Irori\n");
    // Deleted meanwhile, and one that has appeared where a new file was to go.
    fs::remove_file(home.at("notes/a.txt")).expect("removed");
    let error = home
        .save("notes/a.txt", "x", Some(&json!("00")))
        .expect_err("refused");
    assert!(error.starts_with("changed:"), "{error}");
    assert!(home.save("areas.toml", "", None).is_err());
}

#[test]
fn a_broken_file_is_not_saved_and_the_line_is_named() {
    let mut home = Home::new();
    let hash = home.read("areas.toml").expect("the file")["hash"].clone();
    let error = home
        .save("areas.toml", "[areas.hall]\nname = \"Hall\n", Some(&hash))
        .expect_err("refused");
    assert!(
        error.starts_with("line 2: this is not valid TOML"),
        "{error}"
    );
    let hash = home.read(FLOW_FILE).expect("the file")["hash"].clone();
    let error = home
        .save(FLOW_FILE, "{\n\"a\": }", Some(&hash))
        .expect_err("refused");
    assert!(
        error.starts_with("line 2: this is not valid JSON"),
        "{error}"
    );
    assert!(home.upload("notes/new.toml", b"= 1", false).is_err());
    assert_eq!(text(&home.at(FLOW_FILE)), FLOW);
}

#[test]
fn iroris_own_files_keep_their_names_and_some_only_open() {
    let mut home = Home::new();
    for path in ["areas.toml", FLOW_FILE, "flows", "dashboards", "irori.toml"] {
        assert!(
            home.ask("files.delete", json!({ "path": path })).is_err(),
            "{path}"
        );
        let answer = home.ask("files.rename", json!({ "path": path, "to": "x" }));
        assert!(answer.is_err(), "{path}");
    }
    for path in ["irori.toml", "dashboards/hall/index.html"] {
        let hash = home.read(path).expect("it opens")["hash"].clone();
        assert!(home.save(path, "", Some(&hash)).is_err(), "{path}");
        assert!(home.upload(path, b"", true).is_err(), "{path}");
        home.ask("files.download", json!({ "path": path, "offset": 0 }))
            .expect("it downloads");
    }
    assert!(home.save("dashboards/hall/new.html", "x", None).is_err());
    assert!(home.save("backup.toml", "", None).is_err());
    let answer = home.ask(
        "files.rename",
        json!({ "path": "notes/a.txt", "to": "b/c" }),
    );
    assert!(answer.is_err());
    // A file at the top can't become one of Irori's by its name.
    home.save("draft.toml", "", None).expect("saved");
    assert!(
        home.ask(
            "files.rename",
            json!({ "path": "draft.toml", "to": "users.toml" })
        )
        .is_err()
    );
}

#[test]
fn a_deleted_file_comes_back_with_its_folder() {
    let mut home = Home::new();
    assert!(
        home.ask("files.delete", json!({ "path": "notes" }))
            .is_err(),
        "not empty"
    );
    home.ask("files.delete", json!({ "path": "notes/a.txt" }))
        .expect("deleted");
    home.ask("files.delete", json!({ "path": "notes" }))
        .expect("deleted");
    assert!(!home.at("notes").exists());
    let bin = home.ask("files.bin", json!({})).expect("the bin");
    let id = &bin["deleted"][0]["id"];
    home.ask("files.restore", json!({ "id": id, "path": "notes/a.txt" }))
        .expect("restored");
    assert_eq!(text(&home.at("notes/a.txt")), "one");
    let bin = home.ask("files.bin", json!({})).expect("the bin");
    assert_eq!(bin["deleted"], json!([]));

    // One whose name was taken meanwhile stays in the bin.
    home.ask("files.delete", json!({ "path": "notes/a.txt" }))
        .expect("deleted");
    home.save("notes/a.txt", "two", None).expect("saved");
    let bin = home.ask("files.bin", json!({})).expect("the bin");
    let id = &bin["deleted"][0]["id"];
    assert!(
        home.ask("files.restore", json!({ "id": id, "path": "notes/a.txt" }))
            .is_err()
    );
    // What is written in the activity log has to be the file that is removed.
    assert!(
        home.ask("files.forget", json!({ "id": id, "path": "other.txt" }))
            .is_err()
    );
    assert_eq!(text(&home.at("notes/a.txt")), "two");
    home.ask("files.forget", json!({ "id": id, "path": "notes/a.txt" }))
        .expect("gone for good");
    assert!(home.ask("files.kept", json!({ "id": id })).is_err());
}

#[test]
fn a_rename_never_replaces_and_takes_the_versions_along() {
    let mut home = Home::new();
    home.save("notes/b.txt", "b", None).expect("saved");
    let answer = home.ask(
        "files.rename",
        json!({ "path": "notes/a.txt", "to": "b.txt" }),
    );
    assert!(answer.is_err());
    let hash = home.read("notes/a.txt").expect("the file")["hash"].clone();
    home.save("notes/a.txt", "two", Some(&hash)).expect("saved");
    home.ask(
        "files.rename",
        json!({ "path": "notes/a.txt", "to": "A.txt" }),
    )
    .expect("renamed");
    home.ask("files.rename", json!({ "path": "notes", "to": "papers" }))
        .expect("renamed");
    assert_eq!(home.names("papers"), ["A.txt", "b.txt"]);
    let versions = home
        .ask("files.versions", json!({ "path": "papers/A.txt" }))
        .expect("some");
    assert_eq!(versions["versions"].as_array().map(Vec::len), Some(1));
}

#[test]
fn a_rename_leaves_a_deleted_file_of_the_same_name_in_the_bin() {
    let mut home = Home::new();
    home.ask("files.delete", json!({ "path": "notes/a.txt" }))
        .expect("deleted");
    home.save("notes/a.txt", "another file", None)
        .expect("saved");
    home.ask(
        "files.rename",
        json!({ "path": "notes/a.txt", "to": "b.txt" }),
    )
    .expect("renamed");
    let bin = home.ask("files.bin", json!({})).expect("the bin");
    assert_eq!(bin["deleted"][0]["path"], "notes/a.txt");
    let id = &bin["deleted"][0]["id"];
    home.ask("files.restore", json!({ "id": id, "path": "notes/a.txt" }))
        .expect("restored");
    assert_eq!(text(&home.at("notes/a.txt")), "one");
    // One deleted from a folder goes back into it, whatever the folder is called by then.
    home.ask("files.delete", json!({ "path": "notes/a.txt" }))
        .expect("deleted");
    home.ask("files.rename", json!({ "path": "notes", "to": "papers" }))
        .expect("renamed");
    let bin = home.ask("files.bin", json!({})).expect("the bin");
    assert_eq!(bin["deleted"][0]["path"], "papers/a.txt");
}

#[test]
fn a_file_goes_up_and_down_in_parts() {
    let mut home = Home::new();
    let bytes: Vec<u8> = (0..PART * 2 + 7).map(|n| (n % 251) as u8).collect();
    home.upload("notes/plan.bin", &bytes, false)
        .expect("uploaded");
    assert_eq!(
        fs::read(home.at("notes/plan.bin")).expect("the file"),
        bytes
    );

    let mut got = Vec::new();
    let mut mark = Value::Null;
    while (got.len() as u64) < bytes.len() as u64 {
        let ask = json!({ "path": "notes/plan.bin", "offset": got.len(), "mark": mark });
        let part = home.ask("files.download", ask).expect("a part");
        mark = part["mark"].clone();
        got.extend(
            BASE64
                .decode(part["data"].as_str().expect("data"))
                .expect("base64"),
        );
    }
    assert_eq!(got, bytes);
    fs::write(home.at("notes/plan.bin"), "other").expect("written");
    let ask = json!({ "path": "notes/plan.bin", "offset": 0, "mark": mark });
    assert!(home.ask("files.download", ask).is_err());

    assert!(
        home.upload("notes/plan.bin", b"new", false).is_err(),
        "asks first"
    );
    home.upload("notes/plan.bin", b"new", true)
        .expect("replaced");
    let ask = json!({ "path": "notes/plan.bin" });
    let versions = home.ask("files.versions", ask).expect("versions");
    assert_eq!(versions["versions"].as_array().map(Vec::len), Some(1));
    let ask = json!({ "path": "notes/big.bin", "size": LARGEST + 1 });
    assert!(home.ask("files.upload_begin", ask).is_err());
}

#[test]
fn an_upload_is_written_only_where_it_was_begun_and_whole() {
    let mut home = Home::new();
    let begun = home
        .ask(
            "files.upload_begin",
            json!({ "path": "notes/x.bin", "size": 4 }),
        )
        .expect("begun");
    let id = &begun["id"];
    let part = |offset: u64, bytes: &[u8]| json!({ "id": id, "offset": offset, "data": BASE64.encode(bytes) });
    assert!(
        home.ask("files.upload_part", part(1, b"b")).is_err(),
        "out of order"
    );
    assert!(
        home.ask("files.upload_part", part(0, b"abcde")).is_err(),
        "too long"
    );
    home.ask("files.upload_part", part(0, b"ab"))
        .expect("a part");
    let elsewhere = json!({ "id": id, "path": "areas.toml", "replace": true });
    assert!(home.ask("files.upload", elsewhere).is_err());
    let short = json!({ "id": id, "path": "notes/x.bin" });
    assert!(home.ask("files.upload", short).is_err());
    assert!(!home.at("notes/x.bin").exists());
}

#[test]
fn what_is_not_text_is_not_opened_as_text() {
    let mut home = Home::new();
    fs::write(home.at("notes/b.bin"), [0u8, 1, 2]).expect("a file");
    fs::write(home.at("notes/long.txt"), "x".repeat(600 * 1024)).expect("a file");
    fs::write(home.at("notes/p.png"), [1u8]).expect("a file");
    for path in ["notes/b.bin", "notes/long.txt"] {
        let file = home.read(path).expect("it opens");
        assert!(
            file.get("text").is_none() && file.get("picture").is_none(),
            "{path}"
        );
    }
    let file = home.read("notes/p.png").expect("it opens");
    assert_eq!(file["picture"], "data:image/png;base64,AQ==");
}

#[tokio::test]
async fn it_answers_over_the_wire_until_it_is_told_to_stop() {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
    let mut home = Home::new();
    let (core_end, engine_end) = tokio::io::duplex(1 << 20);
    let (read, mut write) = tokio::io::split(core_end);
    let core = async move {
        let ask = |id: u64, path: &str| {
            json!({ "type": "app_request", "id": id, "method": "files.read",
                "params": { "path": path } })
        };
        let hello = json!({ "type": "hello", "settings": {} });
        for line in [hello, ask(7, "secrets.toml"), ask(8, "notes/a.txt")] {
            write
                .write_all(format!("{line}\n").as_bytes())
                .await
                .expect("written");
        }
        let mut lines = tokio::io::BufReader::new(read).lines();
        let mut answers = Vec::new();
        while answers.len() < 2 {
            let line = lines.next_line().await.expect("read").expect("a line");
            let line: Value = serde_json::from_str(&line).expect("JSON");
            if line["id"] == 7 || line["id"] == 8 {
                answers.push(line);
            }
        }
        write
            .write_all(b"{\"type\":\"stop\"}\n")
            .await
            .expect("written");
        answers
    };
    let engine = async {
        let (read, write) = tokio::io::split(engine_end);
        let (_, _client, mut incoming) = irori_protocol::engine::connect(read, write)
            .await
            .expect("connects");
        irori_engine_files::serve(&mut home.files, &mut incoming).await;
    };
    let both = async { tokio::join!(core, engine).0 };
    let answers = tokio::time::timeout(std::time::Duration::from_secs(10), both)
        .await
        .expect("it answers and stops");
    assert!(answers[0]["error"].is_string() && answers[0].get("value").is_none_or(Value::is_null));
    assert_eq!(answers[1]["value"]["text"], "one");
}
