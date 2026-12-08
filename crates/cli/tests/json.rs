//! The shapes of what `--json` prints, as docs/api.md writes them down. Each test runs the program
//! with a store and a cache of its own, which hold nothing.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const PROGRAM: &str = env!("CARGO_BIN_EXE_cli");

/// A store and a cache that nothing else uses.
fn folder(test: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("cli-json-{test}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

fn command(folder: &std::path::Path, words: &[&str]) -> Command {
    let mut command = Command::new(PROGRAM);
    command
        .args(words)
        .env(proto::variable("HOME"), folder.join("home"))
        .env(proto::variable("CACHE"), folder.join("cache"));
    command
}

fn run(test: &str, words: &[&str]) -> (Output, Value) {
    let folder = folder(test);
    let output = command(&folder, words).output().unwrap();
    _ = std::fs::remove_dir_all(&folder);
    let value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{words:?} printed no JSON ({error}): {:?}", output.stdout));
    (output, value)
}

#[test]
fn version_says_which_api() {
    let (output, value) = run("version", &["version", "--json"]);
    assert!(output.status.success());
    assert_eq!(value["name"], proto::NAME);
    assert_eq!(value["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(value["api"], 1);
}

#[test]
fn an_empty_store_has_no_machines() {
    let (output, value) = run("list", &["list", "--json"]);
    assert!(output.status.success());
    assert_eq!(value, json!({ "machines": [] }));
    assert!(output.stderr.is_empty());
}

#[test]
fn images_are_listed_with_their_kind() {
    let (output, value) = run("images", &["images", "--json"]);
    assert!(output.status.success());
    let images = value["images"].as_array().unwrap();
    let debian = images.iter().find(|image| image["id"] == "debian-13").unwrap();
    assert_eq!(debian["kind"], "catalog");
    assert_eq!(debian["os"], "linux");
    assert_eq!(debian["cached"], false);
    assert!(debian["name"].is_string());
    // What a machine of it has at least, which `create` holds to.
    assert_eq!(debian["min_cpus"], 1);
    assert_eq!(debian["min_memory"], 256 << 20);
    assert!(debian["min_disk"].as_u64().unwrap() >= 3 << 30);
    assert!(debian.get("base").is_none());
}

#[test]
fn errors_have_a_code_and_a_message() {
    let (output, value) = run("missing", &["start", "nothing", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(value["error"]["code"], "not-found");
    assert!(value["error"]["message"].is_string());

    let (output, value) = run("invalid", &["list", "--json", "--wrong"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(value["error"]["code"], "invalid-argument");

    let (output, value) = run("unknown", &["nonsense", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(value["error"]["code"], "invalid-argument");

    let (output, value) = run("nothing", &["--json"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(value["error"]["code"], "invalid-argument");
    assert!(output.stderr.is_empty());
}

#[test]
fn watch_says_what_there_is_at_once() {
    let folder = folder("watch");
    let mut child = command(&folder, &["watch", "--json"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap())
        .read_line(&mut line)
        .unwrap();
    _ = child.kill();
    _ = child.wait();
    _ = std::fs::remove_dir_all(&folder);
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap(),
        json!({ "machines": [] })
    );
}

#[test]
fn watch_ends_when_nobody_reads() {
    let folder = folder("watch-closed");
    let mut child = command(&folder, &["watch", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Read its first line, then go: nothing changes in an empty store, so it has to notice.
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap())
        .read_line(&mut line)
        .unwrap();
    drop(child.stdout.take());
    let ended = (0..50).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(100));
        child.try_wait().unwrap().is_some()
    });
    _ = child.kill();
    _ = child.wait();
    _ = std::fs::remove_dir_all(&folder);
    assert!(ended, "watch kept running with nobody reading");
}

#[test]
fn progress_is_an_object_named_by_its_step() {
    let lines = [
        (
            host::Progress::Installing { fraction: 0.5 },
            json!({"progress": "installing", "fraction": 0.5}),
        ),
        (
            host::Progress::Downloading {
                received: 1,
                total: Some(2),
            },
            json!({ "progress": "downloading", "received": 1, "total": 2 }),
        ),
        (
            host::Progress::DownloadingEngine {
                received: 1,
                total: None,
            },
            json!({ "progress": "downloading-engine", "received": 1, "total": null }),
        ),
        (
            host::Progress::WritingDisk { fraction: 0.5 },
            json!({ "progress": "writing-disk", "fraction": 0.5 }),
        ),
        (
            host::Progress::Compressing { fraction: 0.5 },
            json!({ "progress": "compressing", "fraction": 0.5 }),
        ),
        (
            host::Progress::Importing { fraction: 0.5 },
            json!({ "progress": "importing", "fraction": 0.5 }),
        ),
    ];
    for (progress, expected) in lines {
        assert_eq!(serde_json::to_value(progress).unwrap(), expected);
    }
}

#[test]
fn folders_are_shared_and_unshared() {
    let folder = folder("share");
    // A stopped machine, as far as its settings go: sharing needs nothing else.
    let machine = folder.join("home/machines/m");
    std::fs::create_dir_all(&machine).unwrap();
    host::Config {
        version: 2,
        os: host::GuestOs::Linux,
        id: "0".repeat(32),
        name: "m".into(),
        image: "debian-13".into(),
        arch: "arm64".into(),
        cpus: 1,
        memory: 1 << 30,
        disk: host::DiskConfig {
            file: "disk.layer".into(),
            format: host::DiskFormat::Layer,
            size: 1 << 30,
        },
        mac_address: "02:00:00:00:00:01".into(),
        user: "username".into(),
        created: 0,
        snapshots: Vec::new(),
        automatic: None,
        nested: false,
        shares: Vec::new(),
        install: None,
    }
    .save(&machine)
    .unwrap();
    let projects = folder.join("My Projects");
    std::fs::create_dir_all(&projects).unwrap();
    let projects = projects.canonicalize().unwrap();
    let json = |words: &[&str]| {
        let output = command(&folder, words).output().unwrap();
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output.status.code(), value)
    };
    let path = projects.to_str().unwrap();

    let (status, value) = json(&["share", "m", path, "--read-only", "--json"]);
    assert_eq!(status, Some(0), "{value}");
    assert_eq!(
        value,
        json!({ "share": { "name": "My-Projects", "path": path, "read_only": true } })
    );
    let (status, value) = json(&["share", "m", path, "--json"]);
    assert_eq!(
        (status, &value["error"]["code"]),
        (Some(1), &json!("already-exists"))
    );
    let (status, _) = json(&["share", "m", path, "--name", "src", "--json"]);
    assert_eq!(status, Some(0));
    let (status, value) = json(&["share", "m", path, "--name", "a/b", "--json"]);
    assert_eq!(
        (status, &value["error"]["code"]),
        (Some(2), &json!("invalid-argument"))
    );
    let (status, value) = json(&["share", "m", "/nonexistent-folder", "--json"]);
    assert_eq!((status, &value["error"]["code"]), (Some(1), &json!("not-found")));
    let (status, value) = json(&["share", "nothing", path, "--json"]);
    assert_eq!((status, &value["error"]["code"]), (Some(1), &json!("not-found")));

    let (_, value) = json(&["list", "--json"]);
    assert_eq!(
        value["machines"][0]["shares"],
        json!([
            { "name": "My-Projects", "path": path, "read_only": true },
            { "name": "src", "path": path, "read_only": false },
        ])
    );
    std::fs::remove_dir_all(&projects).unwrap();
    let (_, value) = json(&["list", "--json"]);
    assert!(value["machines"][0]["shares"][1]["problem"].is_string());

    let (status, value) = json(&["unshare", "m", "src", "--json"]);
    assert_eq!((status, value), (Some(0), json!({ "unshared": "src" })));
    let (status, value) = json(&["unshare", "m", "src", "--json"]);
    assert_eq!((status, &value["error"]["code"]), (Some(1), &json!("not-found")));
    let (_, value) = json(&["list", "--json"]);
    assert_eq!(value["machines"][0]["shares"].as_array().unwrap().len(), 1);
    _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn mac_restore_options_are_routed_to_the_right_guest() {
    let (failed, result) = run(
        "linux-ipsw",
        &["create", "debian-13", "--ipsw", "unused.ipsw", "--json"],
    );
    assert_eq!(failed.status.code(), Some(2));
    assert_eq!(result["error"]["code"], "invalid-argument");

    let store = folder("failed-restore");
    let (_, images) = run("mac-images", &["images", "--json"]);
    let supported = images["images"]
        .as_array()
        .unwrap()
        .iter()
        .any(|image| image["id"] == "macos");
    let path = store.join("missing.ipsw");
    let failed = command(
        &store,
        &["create", "macos", "--ipsw", path.to_str().unwrap(), "--json"],
    )
    .output()
    .unwrap();
    assert!(!failed.status.success());
    let result: Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert_eq!(
        result["error"]["code"],
        if supported { "io" } else { "unsupported" }
    );
    let machines = store.join("home/machines");
    if machines.exists() {
        assert_eq!(std::fs::read_dir(machines).unwrap().count(), 0);
    }
    std::fs::remove_dir_all(store).unwrap();
}

#[test]
fn a_mac_has_no_scripts_and_no_nesting() {
    let (_, images) = run("mac-options-images", &["images", "--json"]);
    let supported = images["images"]
        .as_array()
        .unwrap()
        .iter()
        .any(|image| image["id"] == "macos");
    for option in [&["--script", "docker"][..], &["--nested"]] {
        let words = [&["create", "macos"][..], option, &["--json"]].concat();
        let (failed, result) = run("mac-options", &words);
        assert_eq!(failed.status.code(), Some(1));
        assert_eq!(result["error"]["code"], "unsupported");
        assert!(
            supported
                || result["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("Apple silicon")
        );
    }
}

#[test]
fn windows_options_are_routed_and_checked_before_any_download() {
    let (failed, result) = run(
        "linux-iso",
        &["create", "debian-13", "--iso", "unused.iso", "--json"],
    );
    assert_eq!(failed.status.code(), Some(2));
    assert_eq!(result["error"]["code"], "invalid-argument");
    let (failed, result) = run(
        "linux-language",
        &["create", "debian-13", "--language", "French", "--json"],
    );
    assert_eq!(failed.status.code(), Some(2));
    assert_eq!(result["error"]["code"], "invalid-argument");

    let store = folder("windows-checks");
    let (_, images) = run("windows-images", &["images", "--json"]);
    let supported = images["images"]
        .as_array()
        .unwrap()
        .iter()
        .any(|image| image["id"] == "windows");
    let code = |words: &[&str]| -> Value {
        let output = command(&store, words).output().unwrap();
        assert!(!output.status.success());
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"]["code"].clone()
    };
    let expected = if supported {
        "invalid-argument"
    } else {
        "unsupported"
    };
    // Checked before Microsoft is asked for Windows.
    assert_eq!(
        code(&["create", "windows", "--language", "Klingon", "--json"]),
        expected
    );
    // Not a disc that a computer starts from.
    let iso = store.join("blank.iso");
    std::fs::write(&iso, vec![0; 64 * 1024]).unwrap();
    let iso = iso.to_str().unwrap();
    assert_eq!(code(&["create", "windows", "--iso", iso, "--json"]), expected);
    // Options that a Windows machine can't have are `unsupported`, as those of a Mac are. What
    // is of another command is an invalid argument.
    for option in [&["--script", "docker"][..], &["--nested"]] {
        let words = [&["create", "windows", "--iso", iso][..], option, &["--json"]].concat();
        assert_eq!(code(&words), "unsupported");
    }
    assert_eq!(
        code(&["create", "windows", "--ipsw", iso, "--json"]),
        if supported {
            "invalid-argument"
        } else {
            "unsupported"
        }
    );
    // Refused before the disc is looked at: without --language, a missing one is `io`.
    let missing = store.join("missing.iso");
    let missing = missing.to_str().unwrap();
    assert_eq!(
        code(&[
            "create",
            "windows",
            "--iso",
            missing,
            "--language",
            "French",
            "--json"
        ]),
        expected
    );
    // Nothing was made, and nothing was downloaded.
    let machines = store.join("home/machines");
    if machines.exists() {
        assert_eq!(std::fs::read_dir(machines).unwrap().count(), 0);
    }
    assert!(!store.join("cache/windows").exists() && !store.join("cache/engine").exists());
    std::fs::remove_dir_all(store).unwrap();
}

#[test]
fn legacy_settings_boot_as_linux_and_refuse_a_native_mac_window() {
    let store = folder("legacy-os");
    let machine = store.join("home/machines/old");
    std::fs::create_dir_all(&machine).unwrap();
    let config = json!({
        "version": 1, "id": "old", "image": "debian-13", "name": "old", "arch": "arm64",
        "cpus": 2, "memory": 1073741824, "disk": {"file": "disk.raw", "format": "raw", "size": 1048576},
        "mac_address": "02:00:00:00:00:01", "user": "dev", "created": 0
    });
    std::fs::write(machine.join("config.json"), serde_json::to_vec(&config).unwrap()).unwrap();
    let info = command(&store, &["info", "old", "--json"]).output().unwrap();
    assert!(info.status.success());
    let info: Value = serde_json::from_slice(&info.stdout).unwrap();
    assert_eq!(info["machine"]["os"], "linux");
    let start = command(&store, &["start", "old", "--gui", "--json"])
        .output()
        .unwrap();
    assert!(!start.status.success());
    let result: Value = serde_json::from_slice(&start.stdout).unwrap();
    assert_eq!(result["error"]["code"], "unsupported");
    std::fs::remove_dir_all(store).unwrap();
}

#[test]
fn screen_commands_end_with_the_status_that_says_how() {
    let status = |test: &str, words: &[&str]| {
        let (output, value) = run(test, words);
        (output.status.code(), value["error"]["code"].clone())
    };
    // A machine that isn't there can't be asked.
    assert_eq!(
        status("look-gone", &["look", "nothing", "--json"]),
        (Some(125), json!("not-found"))
    );
    assert_eq!(
        status("click-gone", &["click", "nothing", "12", "--json"]),
        (Some(125), json!("not-found"))
    );
    assert_eq!(
        status(
            "until-gone",
            &["until", "nothing", "--text", "Done", "--timeout", "1", "--json"]
        ),
        (Some(125), json!("not-found"))
    );
    // A command line that is wrong is, before anything is done.
    assert_eq!(
        status("click-bare", &["click", "nothing", "--json"]),
        (Some(2), json!("invalid-argument"))
    );
    assert_eq!(
        status(
            "until-two",
            &["until", "nothing", "--text", "a", "--gone", "b", "--json"]
        ),
        (Some(2), json!("invalid-argument"))
    );
    assert_eq!(
        status(
            "then-bad",
            &["click", "nothing", "12", "--then", "nonsense", "--json"]
        ),
        (Some(2), json!("invalid-argument"))
    );
    assert_eq!(
        status("look-bare", &["look", "--json"]),
        (Some(2), json!("invalid-argument"))
    );
}

#[test]
fn a_chain_that_fails_says_how_far_it_came() {
    let (output, value) = run(
        "then-down",
        &["look", "nothing", "--then", "click", "12", "--json"],
    );
    assert_eq!(output.status.code(), Some(125));
    assert_eq!(value["steps"], json!([]));
    assert_eq!(value["failed"], 0);
    assert_eq!(value["error"]["code"], "not-found");
}

#[test]
fn allow_needs_a_mac_and_its_password() {
    let (output, value) = run("allow-bare", &["allow", "nothing", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(value["error"]["code"], "invalid-argument");
    let (output, value) = run("allow-gone", &["allow", "nothing", "--password", "x", "--json"]);
    assert_eq!(output.status.code(), Some(125));
    assert_eq!(value["error"]["code"], "not-found");
}

/// A machine that is made and isn't running.
fn stopped(test: &str, os: &str) -> PathBuf {
    let store = folder(test);
    let machine = store.join("home/machines/idle");
    std::fs::create_dir_all(&machine).unwrap();
    let config = json!({
        "version": 1, "id": "idle", "image": "debian-13", "name": "idle", "arch": "arm64", "os": os,
        "cpus": 2, "memory": 1073741824, "disk": {"file": "disk.raw", "format": "raw", "size": 1048576},
        "mac_address": "02:00:00:00:00:01", "user": "dev", "created": 0
    });
    std::fs::write(machine.join("config.json"), serde_json::to_vec(&config).unwrap()).unwrap();
    store
}

#[test]
fn a_stopped_machine_can_no_more_be_asked_than_a_missing_one() {
    let store = stopped("stopped", "linux");
    let status = |words: &[&str]| {
        let output = command(&store, words).output().unwrap();
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output.status.code(), value["error"]["code"].clone())
    };
    for words in [
        vec!["look", "idle", "--json"],
        vec!["click", "idle", "12", "--json"],
        vec!["type", "idle", "hello", "--json"],
        vec!["key", "idle", "Return", "--json"],
        vec!["until", "idle", "--text", "a", "--timeout", "1", "--json"],
    ] {
        let (status, code) = status(&words);
        assert_eq!((status, &code), (Some(125), &json!("not-running")), "{words:?}");
    }
    std::fs::remove_dir_all(store).unwrap();
    let store = stopped("stopped-mac", "macos");
    let output = command(&store, &["allow", "idle", "--password", "x", "--json"])
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        (output.status.code(), &value["error"]["code"]),
        (Some(125), &json!("not-running"))
    );
    std::fs::remove_dir_all(store).unwrap();
}

#[test]
fn allow_on_a_machine_that_is_not_a_mac_says_125_as_the_screen_commands_do() {
    let store = stopped("allow-linux", "linux");
    let output = command(&store, &["allow", "idle", "--password", "x", "--json"])
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        (output.status.code(), &value["error"]["code"]),
        (Some(125), &json!("unsupported"))
    );
    std::fs::remove_dir_all(store).unwrap();
}
