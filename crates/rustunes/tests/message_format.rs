//! `--message-format json` from the outside: offline commands run as a
//! frontend would run them, and every line they print is checked.
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

/// A scratch directory of this test's own.
fn scratch(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "rustunes-message-format-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

/// Run the CLI with `--message-format json`, isolated from this host's
/// settings and state.
fn run(args: &[&str], home: &Path, stdin: &str) -> Output {
    run_with(args, home, stdin, &[])
}

/// `run`, with these environment variables set too.
fn run_with(args: &[&str], home: &Path, stdin: &str, environment: &[(&str, &Path)]) -> Output {
    use std::io::Write;
    let mut child = Command::new(env!("CARGO_BIN_EXE_rustunes"))
        .arg("--message-format")
        .arg("json")
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("USBMUXD_SOCKET_ADDRESS", home.join("no-usbmuxd"))
        .envs(environment.iter().copied())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

/// Every line a record, numbered from 0, from `start` to `result`, and
/// nothing on stderr.
fn checked(output: &Output) -> Vec<Value> {
    assert!(
        output.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    assert!(text.ends_with('\n'), "{text}");
    let records: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line}")))
        .collect();
    for (seq, record) in records.iter().enumerate() {
        assert_eq!(record["seq"], seq, "{record}");
        assert!(record["type"].is_string(), "{record}");
        assert!(record["elapsed_ms"].is_u64(), "{record}");
    }
    assert_eq!(records[0]["type"], "start");
    assert_eq!(records[0]["schema"], "rustunes.messages");
    let result = records.last().unwrap();
    assert_eq!(result["type"], "result");
    assert_eq!(result["exit_code"], output.status.code().unwrap());
    assert_eq!(result["ok"], output.status.success());
    records
}

fn of<'a>(records: &'a [Value], kind: &str) -> Vec<&'a Value> {
    records.iter().filter(|r| r["type"] == kind).collect()
}

fn report<'a>(records: &'a [Value], kind: &str) -> &'a Value {
    let reports: Vec<_> = of(records, "report")
        .into_iter()
        .filter(|r| r["kind"] == kind)
        .collect();
    assert_eq!(reports.len(), 1, "{records:#?}");
    &reports[0]["report"]
}

#[test]
fn inspect_reports_the_source_as_inspect_json_does() {
    let home = scratch("inspect");
    let file = fixtures().join("tone-alac.m4a");
    let output = run(&["inspect", file.to_str().unwrap()], &home, "");
    let records = checked(&output);
    assert!(output.status.success());
    assert_eq!(records[0]["command"], "inspect");
    assert_eq!(records[0]["options"]["file"], file.to_str().unwrap());
    let source = report(&records, "source");
    assert_eq!(source["codec"], "alac");
    assert_eq!(records.last().unwrap()["outcome"], "completed");
}

#[test]
fn validate_and_scan_report_their_json() {
    let home = scratch("validate");
    let file = fixtures().join("tone-mp3-vbr.mp3");
    let output = run(&["validate", file.to_str().unwrap()], &home, "");
    let records = checked(&output);
    let validation = report(&records, "validation");
    assert!(validation["supported_by_current_profile"].is_boolean());

    let output = run(&["scan", fixtures().to_str().unwrap()], &home, "");
    let records = checked(&output);
    let scan = report(&records, "scan");
    assert!(
        scan["selected"].as_array().is_some_and(|s| !s.is_empty()),
        "{scan}"
    );
    let progress = of(&records, "progress");
    assert!(!progress.is_empty());
    assert!(progress.iter().all(|p| p["phase"] == "inspect_sources"));
    // The file in hand is named, and bytes lead the estimate.
    assert!(
        progress.iter().any(|p| p["current"]["path"]
            .as_str()
            .is_some_and(|p| p.ends_with(".m4a"))),
        "{progress:#?}"
    );
    let last = progress.last().unwrap();
    assert_eq!(last["done"], last["total"]);
    assert_eq!(last["percent"], 100.0);
    assert_eq!(last["bytes_done"], last["bytes_total"]);
    // A phase record comes before the progress of its phase.
    let phase = records.iter().position(|r| r["type"] == "phase").unwrap();
    let first = records
        .iter()
        .position(|r| r["type"] == "progress")
        .unwrap();
    assert!(phase < first);
}

#[test]
fn config_reports_the_library_it_sets() {
    let home = scratch("config");
    let output = run(&["config", "library"], &home, "");
    let records = checked(&output);
    let config = report(&records, "config");
    assert_eq!(config["library"], Value::Null);
    assert_eq!(config["changed"], false);

    let library = home.join("music");
    std::fs::create_dir(&library).unwrap();
    let output = run(&["config", "library", library.to_str().unwrap()], &home, "");
    let records = checked(&output);
    let config = report(&records, "config");
    assert_eq!(config["changed"], true);
    assert_eq!(
        config["library"],
        std::fs::canonicalize(&library).unwrap().to_str().unwrap()
    );
}

#[test]
fn config_reports_convert_flac_and_keeps_the_library() {
    let home = scratch("convert-flac");
    let library = home.join("music");
    std::fs::create_dir(&library).unwrap();
    checked(&run(
        &["config", "library", library.to_str().unwrap()],
        &home,
        "",
    ));
    let setting = |value: &[&str]| {
        let output = run(
            &[&["config", "convert-flac"][..], value].concat(),
            &home,
            "",
        );
        report(&checked(&output), "config").clone()
    };
    let config = setting(&[]);
    assert_eq!(config["convert_flac"], false);
    assert_eq!(config["changed"], false);
    for (value, on, changed) in [
        ("on", true, true),
        ("on", true, false),
        ("off", false, true),
        ("true", true, true),
    ] {
        let config = setting(&[value]);
        assert_eq!(config["convert_flac"], on, "{value}");
        assert_eq!(config["changed"], changed, "{value}");
    }
    assert_eq!(setting(&[])["convert_flac"], true);
    let config = report(&checked(&run(&["config", "library"], &home, "")), "config").clone();
    assert_eq!(
        config["library"],
        std::fs::canonicalize(&library).unwrap().to_str().unwrap()
    );
}

#[test]
fn turning_on_artist_links_asks_first_and_says_it_writes_the_files() {
    let home = scratch("link-artists");
    let config = |args: &[&str], stdin: &str| {
        let output = run(&[&["config"][..], args].concat(), &home, stdin);
        let records = checked(&output);
        let asked = of(&records, "confirm")
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        (report(&records, "config").clone(), asked)
    };
    let (setting, asked) = config(&["link-artists"], "");
    assert_eq!(setting["link_artists"], false);
    assert!(asked.is_empty());
    // A no keeps it off; the question names the files and the backup, and the
    // run finishes with outcome "declined" and exit code 0.
    let declined = run(&["config", "link-artists", "on"], &home, "no\n");
    assert_eq!(declined.status.code(), Some(0));
    let declined_records = checked(&declined);
    assert_eq!(declined_records.last().unwrap()["outcome"], "declined");
    let setting = report(&declined_records, "config").clone();
    let asked = of(&declined_records, "confirm")
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        (&setting["link_artists"], &setting["changed"]),
        (&json!(false), &json!(false))
    );
    let [question] = &asked[..] else {
        panic!("one question: {asked:?}")
    };
    assert_eq!(question["code"], "link_artists");
    assert_eq!(question["writes_files"], true);
    let prompt = question["prompt"].as_str().unwrap();
    assert!(prompt.contains(".m4a song files"), "{prompt}");
    assert!(prompt.contains("Back up your library folder"), "{prompt}");
    assert!(
        prompt.contains("sends Apple the album artist names"),
        "{prompt}"
    );
    let (setting, asked) = config(&["link-artists", "on"], "yes\n");
    assert_eq!(
        (&setting["link_artists"], &setting["changed"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(asked.len(), 1);
    // Already on: nothing to ask.
    let (setting, asked) = config(&["link-artists", "on"], "");
    assert_eq!(setting["changed"], false);
    assert!(asked.is_empty());
    let (setting, _) = config(&["link-artists", "off"], "");
    assert_eq!(
        (&setting["link_artists"], &setting["changed"]),
        (&json!(false), &json!(true))
    );
    let (setting, asked) = config(&["link-artists", "on", "--yes"], "");
    assert_eq!(setting["link_artists"], true);
    assert!(asked.is_empty());

    let (setting, _) = config(&["store-country"], "");
    assert_eq!(setting["store_country"], "us");
    let (setting, _) = config(&["store-country", "DE"], "");
    assert_eq!(
        (&setting["store_country"], &setting["changed"]),
        (&json!("de"), &json!(true))
    );
    let refused = run(&["config", "store-country", "germany"], &home, "");
    assert_eq!(refused.status.code(), Some(1));
    checked(&refused);

    let (setting, _) = config(&["artist-link", "The Lanterns", "123"], "");
    assert_eq!(setting["artist_link"], "123");
    // One entry per artist, however it is spelt.
    let (setting, _) = config(&["artist-link", "the lanterns", "none"], "");
    assert_eq!(
        (&setting["artist_link"], &setting["changed"]),
        (&json!("none"), &json!(true))
    );
    let (setting, _) = config(&["artist-link", "Glass Kites", "77"], "");
    assert_eq!(setting["artist_link"], "77");
    let (setting, _) = config(&["artist-link"], "");
    assert_eq!(
        setting["artist_links"],
        json!({"the lanterns": "none", "Glass Kites": "77"})
    );
    let (setting, _) = config(&["artist-link", "Glass Kites", "auto"], "");
    assert_eq!(setting["artist_link"], "auto");
    let refused = run(&["config", "artist-link", "Glass Kites", "abc"], &home, "");
    assert_eq!(refused.status.code(), Some(1));
    checked(&refused);
    let written: Value =
        serde_json::from_slice(&std::fs::read(home.join("config/rustunes/config.json")).unwrap())
            .unwrap();
    assert_eq!(
        written,
        json!({"link_artists": true, "store_country": "de",
               "artist_links": {"the lanterns": "none"}})
    );
}

#[test]
fn a_link_setting_this_version_cannot_use_stops_only_the_commands_that_use_it() {
    let home = scratch("unusable-links");
    let file = home.join("config/rustunes/config.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let write = |text: &str| std::fs::write(&file, text).unwrap();
    let error = |output: &Output| {
        assert_eq!(output.status.code(), Some(1));
        checked(output).last().unwrap()["error"].to_string()
    };
    let config = |args: &[&str]| {
        let output = run(&[&["config"][..], args].concat(), &home, "");
        report(&checked(&output), "config").clone()
    };
    let plan = ["plan", "music", "--snapshot", "none"];
    write(
        r#"{"link_artists":"yes","store_country":7,"artist_links":{"The Lanterns":"abc","Glass Kites":77}}"#,
    );
    // Commands that never use the link settings run.
    let records = checked(&run(&["cache", "stats"], &home, ""));
    assert_eq!(report(&records, "cache_statistics")["entries"], 0);
    assert!(config(&["library"])["library"].is_null());
    let status = error(&run(
        &["status", "--snapshot", "none", "--journal", "none"],
        &home,
        "",
    ));
    assert!(!status.contains("link-artists"), "{status}");
    // A command that plans additions refuses, naming the fix.
    let refused = error(&run(&plan, &home, ""));
    assert!(
        refused.contains("rustunes config link-artists on"),
        "{refused}"
    );
    // Each setter reads only what it sets, and replaces what it cannot use.
    assert_eq!(
        config(&["artist-link"])["artist_links"],
        json!({"The Lanterns": "unusable", "Glass Kites": "77"})
    );
    assert_eq!(
        config(&["artist-link", "the lanterns"])["artist_link"],
        "unusable"
    );
    let set = config(&["artist-link", "Glass Kites", "auto"]);
    assert_eq!(
        (&set["artist_link"], &set["changed"]),
        (&json!("auto"), &json!(true))
    );
    let set = config(&["artist-link", "The Lanterns", "5"]);
    assert_eq!(
        (&set["artist_link"], &set["changed"]),
        (&json!("5"), &json!(true))
    );
    // Declining `config link-artists on` over an unusable value leaves the file
    // untouched and reports "unusable" instead of falsely claiming it is off.
    let declined = run(&["config", "link-artists", "on"], &home, "no\n");
    assert_eq!(declined.status.code(), Some(0));
    let declined_records = checked(&declined);
    assert_eq!(declined_records.last().unwrap()["outcome"], "declined");
    let declined_report = report(&declined_records, "config");
    assert_eq!(
        (
            &declined_report["link_artists"],
            &declined_report["changed"]
        ),
        (&json!("unusable"), &json!(false))
    );
    let still_unusable: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(still_unusable["link_artists"], json!("yes"));
    let set = config(&["link-artists", "on", "--yes"]);
    assert_eq!(
        (&set["link_artists"], &set["changed"]),
        (&json!(true), &json!(true))
    );
    // A store country this version cannot use stops only a run that links.
    let refused = error(&run(&plan, &home, ""));
    assert!(
        refused.contains("rustunes config store-country"),
        "{refused}"
    );
    let set = config(&["store-country", "de"]);
    assert_eq!(
        (&set["store_country"], &set["changed"]),
        (&json!("de"), &json!(true))
    );
    let written: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        written,
        json!({"link_artists": true, "store_country": "de", "artist_links": {"The Lanterns": "5"}})
    );
    write(r#"{"store_country":7}"#);
    let other = error(&run(&plan, &home, ""));
    assert!(!other.contains("store-country"), "{other}");
    // Hand-set links that are no list at all are reported as unusable and
    // replaced by the first one set.
    write(r#"{"artist_links":"some"}"#);
    assert_eq!(config(&["artist-link"])["artist_links"], json!("unusable"));
    assert_eq!(
        config(&["artist-link", "Glass Kites"])["artist_link"],
        json!("unusable")
    );
    let human = Command::new(env!("CARGO_BIN_EXE_rustunes"))
        .args(["config", "artist-link", "Glass Kites"])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .output()
        .unwrap();
    assert!(human.status.success());
    let stdout = String::from_utf8_lossy(&human.stdout);
    let stderr = String::from_utf8_lossy(&human.stderr);
    assert!(stdout.trim().is_empty(), "unexpected stdout: {stdout:?}");
    assert!(
        stderr.contains("cannot be used") && stderr.contains("rustunes config artist-link"),
        "{stderr}"
    );
    config(&["artist-link", "Glass Kites", "none"]);
    let written: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(written, json!({"artist_links": {"Glass Kites": "none"}}));
    // A settings file that is no JSON stops what reads it, and nothing else.
    write("{");
    let records = checked(&run(&["cache", "stats"], &home, ""));
    assert_eq!(report(&records, "cache_statistics")["entries"], 0);
}

#[test]
fn artist_lookup_runs_before_wifi_fallback() {
    let home = scratch("artist-lookup-before-wifi");
    let music = home.join("music");
    std::fs::create_dir_all(&music).unwrap();
    let config_file = home.join("config/rustunes/config.json");
    std::fs::create_dir_all(config_file.parent().unwrap()).unwrap();
    // Invalid store_country fails inside `artist_lookup::before_phone`.
    // Because `before_phone` runs before `device.or_wifi()`, `push` must fail
    // on store-country without probing usbmuxd or emitting `looking_over_wifi`.
    std::fs::write(&config_file, r#"{"link_artists":true,"store_country":7}"#).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rustunes"))
        .args([
            "--message-format",
            "json",
            "push",
            music.to_str().unwrap(),
            "--dry-run",
        ])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env_remove("USBMUXD_SOCKET_ADDRESS")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let records = checked(&output);
    let has_wifi_notice = records
        .iter()
        .any(|r| r["type"] == "notice" && r["code"] == "looking_over_wifi");
    assert!(
        !has_wifi_notice,
        "artist_lookup must run before Wi-Fi fallback: {records:?}"
    );
    let err = records.last().unwrap()["error"]["message"]
        .as_str()
        .unwrap();
    assert!(err.contains("store-country"), "{err}");
}

#[test]
fn going_back_to_the_lookup_drops_what_earlier_lookups_found() {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let home = scratch("artist-link-auto");
    let state = home.join("state/rustunes");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&state)
        .unwrap();
    let cache = state.join("artist-links.json");
    let found = |id: u64, name: &str| json!({"result": "found", "name": name, "apple_music_artist_id": id.to_string(), "checked": 1});
    let saved = json!({"schema": "rustunes.artist-links", "countries": {
        "de": {"the lanterns": found(99, "The Lanterns"), "glass kites": found(7, "Glass Kites")},
        "us": {"the lanterns": found(99, "The Lanterns")},
    }});
    std::io::Write::write_all(
        &mut std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&cache)
            .unwrap(),
        &serde_json::to_vec(&saved).unwrap(),
    )
    .unwrap();
    let config = |args: &[&str]| {
        let output = run(&[&["config", "artist-link"][..], args].concat(), &home, "");
        report(&checked(&output), "config").clone()
    };
    let set = config(&["The Lanterns", "11"]);
    assert_eq!(set["changed"], true);
    let set = config(&["the lanterns", "auto"]);
    assert_eq!(
        (&set["artist_link"], &set["changed"]),
        (&json!("auto"), &json!(true))
    );
    let kept: Value = serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
    // The rest is kept, its ID now written as a string.
    assert_eq!(
        kept["countries"],
        json!({"de": {"glass kites": {"result": "found", "name": "Glass Kites",
                                      "apple_music_artist_id": "7", "checked": 1}}})
    );
    // Nothing left to drop: nothing changes.
    let set = config(&["The Lanterns", "auto"]);
    assert_eq!(set["changed"], false);
}

#[test]
fn turning_on_artist_links_without_a_terminal_needs_yes() {
    let home = scratch("link-artists-terminal");
    let output = Command::new(env!("CARGO_BIN_EXE_rustunes"))
        .args(["config", "link-artists", "on"])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Back up your library folder"), "{stderr}");
    assert!(stderr.contains("--yes"), "{stderr}");
    assert!(!home.join("config/rustunes/config.json").exists());
}

#[test]
#[cfg_attr(
    target_os = "cygwin",
    ignore = "with an empty PATH the program does not find its DLL, and FLAC conversion is only offered on Linux"
)]
fn convert_flac_on_needs_ffmpeg_before_anything_else() {
    let home = scratch("convert-flac-ffmpeg");
    let empty = home.join("empty-path");
    std::fs::create_dir(&empty).unwrap();
    let snapshot = home.join("no-snapshot");
    let plan = ["plan", "music", "--snapshot", snapshot.to_str().unwrap()];
    let failure = |output: &Output| {
        assert_eq!(output.status.code(), Some(1));
        let records = checked(output);
        records.last().unwrap()["error"].clone()
    };
    // Off by default: the plan fails on its missing snapshot, not on FFmpeg.
    let error = failure(&run_with(&plan, &home, "", &[("PATH", &empty)]));
    assert!(!error.to_string().contains("FFmpeg"), "{error}");
    checked(&run(&["config", "convert-flac", "on"], &home, ""));
    // On: one plain message says why FFmpeg is needed, how to get it and how
    // to do without it; the cause says only what is wrong.
    let error = failure(&run_with(&plan, &home, "", &[("PATH", &empty)]));
    let message = error["message"].as_str().unwrap();
    for part in [
        "which needs FFmpeg",
        "dnf install ffmpeg-free",
        "rustunes config convert-flac off",
    ] {
        assert!(message.contains(part), "{message}");
    }
    assert_eq!(
        error["causes"],
        serde_json::json!(["FFmpeg is not installed"])
    );
    assert_eq!(
        error.to_string().matches("needs FFmpeg").count(),
        1,
        "{error}"
    );
}

#[test]
fn the_old_flac_to_alac_flag_is_a_usage_error_naming_the_setting() {
    let home = scratch("flac-to-alac");
    for args in [
        &["sync", "--flac-to-alac"][..],
        &["push", "music", "--flac-to-alac"],
        &["plan", "music", "--snapshot", "saved", "--flac-to-alac"],
    ] {
        let output = run(args, &home, "");
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let records = checked(&output);
        let result = records.last().unwrap();
        assert_eq!(result["outcome"], "usage_error", "{args:?}");
        let message = result["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("`--flac-to-alac` is now a setting")
                && message.contains("rustunes config convert-flac on"),
            "{message}"
        );
    }
    // Refused before the settings are read: nothing was written.
    assert!(!home.join("config").exists());
}

#[test]
fn cache_and_completions_report_their_output() {
    let home = scratch("cache");
    let output = run(&["cache", "stats"], &home, "");
    let records = checked(&output);
    assert_eq!(report(&records, "cache_statistics")["entries"], 0);

    let output = run(&["cache", "prune", "--dry-run"], &home, "");
    let records = checked(&output);
    assert_eq!(report(&records, "cache_prune")["removed"], 0);
    assert_eq!(records.last().unwrap()["outcome"], "dry_run");

    for shell in ["bash", "zsh", "fish"] {
        let output = run(&["completions", shell], &home, "");
        let records = checked(&output);
        let completions = report(&records, "completions");
        assert_eq!(completions["shell"], shell);
        assert!(
            completions["script"]
                .as_str()
                .is_some_and(|s| s.contains("message-format")),
            "{shell}"
        );
    }
}

#[test]
fn an_error_is_the_result_and_nothing_else() {
    let home = scratch("error");
    let missing = home.join("missing.m4a");
    let output = run(&["inspect", missing.to_str().unwrap()], &home, "");
    assert_eq!(output.status.code(), Some(1));
    let records = checked(&output);
    assert_eq!(records.len(), 2, "{records:#?}");
    let result = &records[1];
    assert_eq!(result["outcome"], "failed");
    assert!(
        result["error"]["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty())
    );
    assert!(result["error"]["causes"].is_array());
}

#[test]
fn a_command_line_clap_refuses_is_a_usage_error() {
    let home = scratch("usage");
    let output = run(&["no-such-command"], &home, "");
    assert_eq!(output.status.code(), Some(2));
    let records = checked(&output);
    let result = records.last().unwrap();
    assert_eq!(result["outcome"], "usage_error");
    assert!(
        result["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("no-such-command"))
    );
}

#[test]
fn a_command_that_needs_the_phone_fails_as_a_record_without_one() {
    let home = scratch("phone");
    let output = run(&["device", "info"], &home, "");
    assert_eq!(output.status.code(), Some(1));
    let records = checked(&output);
    assert_eq!(records.last().unwrap()["outcome"], "failed");
}

#[test]
fn unusable_library_setting_stops_only_commands_that_use_it() {
    let home = scratch("unusable-library");
    let file = home.join("config/rustunes/config.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, r#"{"library":123,"convert_flac":true}"#).unwrap();

    // Unrelated config commands and cache commands still work.
    let records = checked(&run(&["config", "convert-flac"], &home, ""));
    assert_eq!(report(&records, "config")["convert_flac"], true);
    let records = checked(&run(&["cache", "stats"], &home, ""));
    assert_eq!(report(&records, "cache_statistics")["entries"], 0);

    // Reading the library setting refuses with a pointer to `config library DIR`.
    let refused = run(&["config", "library"], &home, "");
    assert_eq!(refused.status.code(), Some(1));
    let error = checked(&refused).last().unwrap()["error"].to_string();
    assert!(error.contains("rustunes config library DIR"), "{error}");

    // Setting the library directory replaces the unusable value.
    let music = home.join("music");
    std::fs::create_dir(&music).unwrap();
    let set = run(&["config", "library", music.to_str().unwrap()], &home, "");
    assert!(set.status.success());
    let records = checked(&set);
    assert_eq!(
        report(&records, "config")["library"],
        std::fs::canonicalize(&music).unwrap().to_str().unwrap()
    );
}

/// Build a minimal valid empty snapshot on disk for offline `plan` CLI tests.
fn empty_snapshot(directory: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(directory.join("catalog")).unwrap();
    // On Windows a new folder takes the access of the one it is in, not the umask's
    for private in [directory, &directory.join("catalog")] {
        std::fs::set_permissions(private, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let database = directory.join("catalog/MediaLibrary.sqlitedb");
    music_protocol::test_support::catalogue::copy_closed_collection_fixture(&database);
    let catalog =
        music_protocol::catalogue::sqlite::read_snapshot(&database, None, directory).unwrap();
    let database_pid = catalog.database_pid();
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch(
            "DELETE FROM item; DELETE FROM item_extra; DELETE FROM item_store;
             DELETE FROM item_state; DELETE FROM item_stats;",
        )
        .unwrap();
    connection.close().unwrap();
    let catalog =
        music_protocol::catalogue::sqlite::read_snapshot(&database, None, directory).unwrap();
    let prefs =
        music_protocol::catalogue::prefs::adoption(database_pid, 0x0102_0304_0506_0708, "rustunes")
            .unwrap()
            .raw;
    let library = music_protocol::catalogue::identity::parse(&prefs).unwrap();
    let hashes = catalog.source_hashes();
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let progress_sha = {
        use sha2::Digest;
        hex(&sha2::Sha256::digest(b"progress"))
    };
    let index = json!({
        "schema": "rustunes.device-audio-index",
        "complete": true,
        "identity": {
            "device_identifier_sha256": hex(&[7; 32]),
            "library_identity_sha256": hex(&library.binding_sha256()),
        },
        "catalog": {
            "database_sha256": hex(&hashes.database),
            "database_bytes": hashes.database_bytes,
            "wal_sha256": null,
            "wal_bytes": null,
            "persisted_media_anchor": catalog.persisted_media_anchor(),
        },
        "track_count": 0,
        "total_bytes": 0,
        "alac_track_count": 0,
        "other_track_count": 0,
        "records": [],
        "other_records": [],
        "unfilled_records": [],
        "encoded_audio_kind": "encoded-alac-not-pcm",
        "progress_sha256": progress_sha,
        "completed_unix_time_ns": "1",
        "fresh_prefs_before_after_components_equal": true,
        "atomic_snapshot_claim": false,
        "catalog_metadata": {},
    });
    for name in [
        "before-iTunesPrefs",
        "before-iTunesPrefs.plist",
        "after-iTunesPrefs",
        "after-iTunesPrefs.plist",
    ] {
        std::fs::write(directory.join(name), &prefs).unwrap();
    }
    std::fs::write(
        directory.join("complete-index.json"),
        serde_json::to_vec(&index).unwrap(),
    )
    .unwrap();
    std::fs::write(directory.join("progress.jsonl"), b"progress").unwrap();
    for file in std::fs::read_dir(directory)
        .unwrap()
        .map(|e| e.unwrap().path())
        .chain([database])
    {
        if file.is_file() {
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
}

#[test]
fn plan_json_with_link_artists_on_writes_pure_json_and_message_format_reports_convert_flac() {
    let home = scratch("plan-json-links");
    let snapshot = home.join("snapshot");
    empty_snapshot(&snapshot);
    let music = home.join("music");
    std::fs::create_dir(&music).unwrap();
    let m4a = music.join("song.m4a");
    std::fs::copy(fixtures().join("tone-alac.m4a"), &m4a).unwrap();
    let meta = music_protocol::media::metadata::read(&m4a).unwrap();
    let scalar = meta.projected().unwrap();
    let artist = scalar.album_artist.unwrap_or(scalar.artist);

    // Enable link-artists and set the artist's link by hand so zero network
    // requests occur.
    assert!(
        run(&["config", "link-artists", "on", "--yes"], &home, "")
            .status
            .success()
    );
    assert!(
        run(&["config", "artist-link", artist, "12345"], &home, "")
            .status
            .success()
    );

    // `rustunes plan --json` (without --message-format json) must write only
    // valid JSON on stdout with no trailing plain-text artist links list.
    let plain_json = Command::new(env!("CARGO_BIN_EXE_rustunes"))
        .args([
            "plan",
            music.to_str().unwrap(),
            "--snapshot",
            snapshot.to_str().unwrap(),
            "--json",
        ])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("USBMUXD_SOCKET_ADDRESS", home.join("no-usbmuxd"))
        .output()
        .unwrap();
    assert!(
        plain_json.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&plain_json.stderr)
    );
    let stdout = String::from_utf8(plain_json.stdout).unwrap();
    let parsed: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("plan --json stdout is not valid JSON: {e}\n{stdout}"));
    assert_eq!(parsed["apple_music_artist_ids"][artist], "12345");

    // `--message-format json` plan report carries `convert_flac` and also emits
    // the `artist_links` report.
    let output = run(
        &[
            "plan",
            music.to_str().unwrap(),
            "--snapshot",
            snapshot.to_str().unwrap(),
        ],
        &home,
        "",
    );
    assert!(output.status.success());
    let records = checked(&output);
    let plan = report(&records, "plan");
    let add = plan["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "add")
        .unwrap();
    assert_eq!(add["convert_flac"], false);
    assert!(add.get("flac_to_alac").is_none());
    let links = report(&records, "artist_links");
    assert_eq!(links["artists"][0]["apple_music_artist_id"], "12345");
}

#[test]
fn profile_skipped_m4a_is_excluded_from_lookups_and_stays_untouched_on_push() {
    use std::os::unix::fs::PermissionsExt;

    let home = scratch("skipped-m4a-push");
    let snapshot = home.join("snapshot");
    empty_snapshot(&snapshot);
    let music = home.join("music");
    std::fs::create_dir(&music).unwrap();
    // Blank out the album tag of an ALAC .m4a so planning skips it
    // (`unsupported_source` / `invalid_tag_text`) while still finishing ready.
    let mut skipped_bytes = std::fs::read(fixtures().join("tone-alac.m4a")).unwrap();
    let needle = b"Format album";
    let pos = skipped_bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("fixture contains album text");
    skipped_bytes[pos..pos + needle.len()].fill(b' ');
    let skipped_path = music.join("skipped.m4a");
    std::fs::write(&skipped_path, &skipped_bytes).unwrap();

    // Enable link-artists and seed artist-links.json with a cached lookup for
    // the file's artist so any accidental lookup or tag write would run offline
    // and modify the file.
    assert!(
        run(&["config", "link-artists", "on", "--yes"], &home, "")
            .status
            .success()
    );
    let state = home.join("state/rustunes");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let cache = state.join("artist-links.json");
    let saved = json!({
        "schema": "rustunes.artist-links",
        "countries": {
            "us": {
                "format artist": {
                    "result": "found",
                    "name": "Format artist",
                    "apple_music_artist_id": "42",
                    "checked": 1_000_000_000u64,
                }
            }
        }
    });
    std::fs::write(&cache, serde_json::to_vec(&saved).unwrap()).unwrap();
    std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o600)).unwrap();

    // `plan` skips the file while staying ready, and excludes it from `artist_links`.
    let plan_output = run(
        &[
            "plan",
            music.to_str().unwrap(),
            "--snapshot",
            snapshot.to_str().unwrap(),
        ],
        &home,
        "",
    );
    assert!(plan_output.status.success());
    let plan_records = checked(&plan_output);
    let plan = report(&plan_records, "plan");
    assert_eq!(plan["ready"], true);
    assert_eq!(plan["skipped"], 1);
    assert_eq!(report(&plan_records, "artist_links")["artists"], json!([]));

    // `push` runs artist lookup before reaching the phone and must neither
    // report any artist links nor modify the skipped .m4a file.
    let push_output = run(
        &[
            "push",
            music.to_str().unwrap(),
            "--snapshot",
            snapshot.to_str().unwrap(),
        ],
        &home,
        "",
    );
    let push_records = checked(&push_output);
    assert!(
        of(&push_records, "notice")
            .into_iter()
            .all(|n| n["code"] != "artist_tags_written" && n["code"] != "artist_links")
    );
    assert_eq!(
        std::fs::read(&skipped_path).unwrap(),
        skipped_bytes,
        "profile-skipped .m4a must stay untouched on disk"
    );
}

#[test]
fn sync_refuses_invalid_artist_settings_before_device_or_delete_work() {
    use std::os::unix::fs::PermissionsExt;
    let home = scratch("sync-bad-artists");
    let library = home.join("library");
    let config_dir = home.join("config/rustunes");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::set_permissions(&config_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = config_dir.join("config.json");
    std::fs::write(
        &config,
        serde_json::to_vec(&serde_json::json!({
            "library": library,
            "artist_separator": "/",
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
    for args in [&["sync"][..], &["sync", "--replace-changed"]] {
        let output = run(args, &home, "");
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let records = checked(&output);
        // Must fail immediately after `start` without entering any device or
        // deletion phase or creating a run directory.
        assert_eq!(of(&records, "phase").len(), 0, "{args:?}: {records:#?}");
        let message = records.last().unwrap()["error"]["message"]
            .as_str()
            .unwrap_or("");
        assert!(
            message.contains("rustunes config artist-separator"),
            "{args:?}: {message}"
        );
        assert!(
            !home.join("state/rustunes/runs").exists(),
            "{args:?}: run directory must not be created"
        );
    }
}

#[test]
fn plan_and_validate_refuse_invalid_artist_settings_before_snapshot_or_decode() {
    use std::os::unix::fs::PermissionsExt;
    let home = scratch("plan-validate-bad-artists");
    let library = home.join("library");
    let config_dir = home.join("config/rustunes");
    let missing_snapshot = home.join("no-such-snapshot");
    let missing_file = home.join("no-such-track.m4a");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::set_permissions(&config_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = config_dir.join("config.json");
    std::fs::write(
        &config,
        serde_json::to_vec(&serde_json::json!({
            "library": library,
            "artist_separator": "/",
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
    let snap = missing_snapshot.to_str().unwrap();
    let file = missing_file.to_str().unwrap();
    for args in [
        vec!["plan", "--snapshot", snap],
        vec!["plan", "--add-only", "--snapshot", snap],
        vec!["plan", "--add-remove", "--snapshot", snap],
        vec!["plan", "--remove-missing", "--snapshot", snap],
        vec!["plan", "--replace-changed", "--snapshot", snap],
        vec!["plan", "--replace-library", "--snapshot", snap],
        vec!["validate", "--decode", file],
    ] {
        let output = run(&args, &home, "");
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let records = checked(&output);
        // Must fail immediately after `start` without emitting `read_snapshot`
        // or `decode` phases.
        assert_eq!(of(&records, "phase").len(), 0, "{args:?}: {records:#?}");
        let message = records.last().unwrap()["error"]["message"]
            .as_str()
            .unwrap_or("");
        assert!(
            message.contains("rustunes config artist-separator"),
            "{args:?}: {message}"
        );
    }
}

#[test]
fn wifi_commands_refuse_invalid_artist_settings_before_wifi_discovery_or_source_reads() {
    use std::os::unix::fs::PermissionsExt;
    let home = scratch("wifi-bad-artists");
    let library = home.join("library");
    let config_dir = home.join("config/rustunes");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::set_permissions(&config_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = config_dir.join("config.json");
    let missing_plan = home.join("plan.json");
    let missing_snap = home.join("snapshot");
    let missing_journal = home.join("journal");
    let missing_trace = home.join("trace");
    for (setting, expected) in [
        (
            serde_json::json!({"library": library, "album_artist": "future-mode"}),
            "rustunes config album-artist",
        ),
        (
            serde_json::json!({"library": library, "artist_separator": "/"}),
            "rustunes config artist-separator",
        ),
    ] {
        std::fs::write(&config, serde_json::to_vec(&setting).unwrap()).unwrap();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
        for args in [
            vec!["--wifi", "--wifi-address", "127.0.0.1", "sync"],
            vec![
                "--wifi",
                "--wifi-address",
                "127.0.0.1",
                "push",
                library.to_str().unwrap(),
            ],
            vec![
                "--wifi",
                "--wifi-address",
                "127.0.0.1",
                "prune",
                library.to_str().unwrap(),
            ],
            vec![
                "--wifi",
                "--wifi-address",
                "127.0.0.1",
                "apply",
                missing_plan.to_str().unwrap(),
                "--snapshot",
                missing_snap.to_str().unwrap(),
                "--journal",
                missing_journal.to_str().unwrap(),
                "--trace-dir",
                missing_trace.to_str().unwrap(),
            ],
        ] {
            let output = run(&args, &home, "");
            assert_eq!(output.status.code(), Some(1), "{args:?}");
            let records = checked(&output);
            assert_eq!(of(&records, "phase").len(), 0, "{args:?}: {records:#?}");
            let message = records.last().unwrap()["error"]["message"]
                .as_str()
                .unwrap_or("");
            assert!(message.contains(expected), "{args:?}: {message}");
        }
        // Unrelated commands and `config` commands still run.
        let stats = checked(&run(&["cache", "stats"], &home, ""));
        assert_eq!(report(&stats, "cache_statistics")["entries"], 0);
    }
    // Setting a valid value via `config` still works while invalid.
    let fixed = checked(&run(&["config", "artist-separator", "; "], &home, ""));
    assert_eq!(report(&fixed, "config")["artist_separator"], "; ");
}

#[test]
fn plan_reuses_upfront_artist_settings_once_per_run() {
    let home = scratch("plan-artist-settings-once");
    let snapshot = home.join("snapshot");
    empty_snapshot(&snapshot);
    let music = home.join("music");
    std::fs::create_dir(&music).unwrap();
    std::fs::copy(fixtures().join("tone-alac.m4a"), music.join("song.m4a")).unwrap();
    let snap = snapshot.to_str().unwrap();
    let dir = music.to_str().unwrap();
    for args in [
        vec!["plan", dir, "--snapshot", snap],
        vec!["plan", dir, "--replace-library", "--snapshot", snap],
    ] {
        let output = run(&args, &home, "");
        assert!(
            output.status.success(),
            "{args:?}: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let records = checked(&output);
        let log_path = records[0]["log"].as_str().unwrap();
        let log = std::fs::read_to_string(log_path).unwrap();
        assert_eq!(
            log.matches("artist settings").count(),
            1,
            "{args:?} logged artist settings more than once:\n{log}"
        );
    }
}
