use super::{Cli, Command, relevant_syslog};
use clap::{CommandFactory, Parser};

#[test]
fn mpeg_keep_text_reports_matched_ownership() {
    for (ownership, expected) in [
        ("inserted_by_us", "ownership: inserted_by_us"),
        ("unowned", "ownership: unowned"),
    ] {
        let matches = [crate::engine::planning::additive::ExistingMatch {
            track_id: "0000000000000001".into(),
            wire_id: "0000000000000001".into(),
            path: "iTunes_Control/Music/F00/TEST.mp3".into(),
            codec: "mpeg1_layer3",
            encoded_audio_equal: true,
            full_container_equal: true,
            match_basis: Some("full_file_equality_with_mpeg_layout"),
            ownership,
            catalog_differences: vec![],
            canonicalized_fields: vec![],
            device_file_sha256: None,
        }];
        let mut out = Vec::new();
        super::write_mpeg_keep(&mut out, "track.mp3", &matches).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(expected), "{text}");
        assert!(text.contains("catalogue metadata and artwork preserved"));
        assert_eq!(matches[0].ownership, ownership);
        if ownership != "unowned" {
            assert!(!text.contains("unowned"));
        }
    }
}

#[test]
fn mpeg_keep_text_never_invents_missing_ownership() {
    let mut out = Vec::new();
    super::write_mpeg_keep(&mut out, "track.mp3", &[]).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("ownership: not established"));
    assert!(!text.contains("unowned"));
}

#[test]
fn nested_help_and_completions_need_no_local_state() {
    for args in [
        vec!["tool", "cache", "--help"],
        vec!["tool", "cache", "prune", "--help"],
    ] {
        let help = Cli::try_parse_from(args).err().unwrap();
        assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
    }
    use super::completions::{Shell, script};
    let bash = script(Shell::Bash, Cli::command()).unwrap();
    let mut lines = bash.lines();
    lines
        .find(|line| line.trim() == "rustunes__subcmd__cache__subcmd__prune)")
        .unwrap();
    let prune_options = lines.next().unwrap();
    for name in ["--dry-run", "--unseen-days", "--json", "--device"] {
        assert!(prune_options.contains(name), "{name}");
    }
    let fish = script(Shell::Fish, Cli::command()).unwrap();
    for name in ["dry-run", "unseen-days", "json", "device"] {
        assert!(
            fish.lines().any(|line| line.contains(
                "__fish_rustunes_using_subcommand cache; and __fish_seen_subcommand_from prune"
            ) && line.contains(&format!(" -l {name}"))),
            "{name}"
        );
    }
    let zsh = script(Shell::Zsh, Cli::command()).unwrap();
    assert!(zsh.starts_with("#compdef rustunes"));
    assert!(zsh.contains("'--unseen-days=["));
}

#[test]
fn artwork_plan_text_discloses_both_recent_counters() {
    for play in [0, 4] {
        let plan = crate::engine::planning::additive::tests::artwork_disclosure_test_plan(play, 3);
        let mut out = Vec::new();
        super::write_artwork_recent_disclosure(&mut out, &plan).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("recent-skip counters on 1 tracks"), "{text}");
        assert!(text.contains("RECENT SKIP"), "{text}");
        assert!(text.contains("3 -> 0"), "{text}");
        assert!(
            text.contains("both recent counters unchanged or reset all to zero"),
            "{text}"
        );
        assert!(text.contains("RECENT PLAY") == (play > 0), "{text}");
    }
}

#[test]
fn artwork_plan_text_play_only_disclosure_and_zero_silence() {
    let plan = crate::engine::planning::additive::tests::artwork_disclosure_test_plan(4, 0);
    let mut out = Vec::new();
    super::write_artwork_recent_disclosure(&mut out, &plan).unwrap();
    assert_eq!(out,b"Artwork import may reset recent-play counters on 1 tracks; lifetime counts must stay unchanged.\nRECENT PLAY \"ffffffffffffffff\": 4 -> 0\n");
    let plan = crate::engine::planning::additive::tests::artwork_disclosure_test_plan(0, 0);
    let mut out = Vec::new();
    super::write_artwork_recent_disclosure(&mut out, &plan).unwrap();
    assert!(out.is_empty());
}

#[test]
fn removal_cli_accepts_explicit_confirmation_and_preserves_full_prune_scope() {
    assert!(matches!(
        Cli::try_parse_from([
            "tool",
            "--device",
            "chosen-device",
            "delete",
            "0123456789abcdef",
            "--snapshot",
            "saved",
            "--journal",
            "journal",
            "--yes",
            "--json",
        ])
        .unwrap()
        .command,
        Command::Delete { .. }
    ));
    for command in ["delete", "prune", "clear"] {
        let mut args = vec!["tool", command];
        match command {
            "delete" => args.push("0123456789abcdef"),
            "prune" => args.push("music"),
            _ => {}
        }
        args.extend(["--dry-run", "--snapshot", "saved", "--output", "plan.json"]);
        assert!(Cli::try_parse_from(&args).is_ok(), "{command}");
        args.extend(["--seconds", "1801"]);
        assert!(Cli::try_parse_from(&args).is_err(), "{command}");
    }
    for flag in ["--include", "--exclude"] {
        assert!(Cli::try_parse_from(["tool", "prune", "music", flag, "partial"]).is_err());
    }
    for flag in ["--no-recursive", "--include-backups"] {
        assert!(Cli::try_parse_from(["tool", "prune", "music", flag]).is_err());
    }
    assert!(Cli::try_parse_from(["tool", "prune", "music", "--recursive"]).is_ok());
}

#[tokio::test]
async fn deletion_id_errors_remain_runtime_errors_before_engine_effects() {
    let engine = crate::engine::Engine::new(
        crate::engine::Config {
            device: crate::engine::DeviceConfig::default(),
            deadline: None,
            cancelled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            artists: crate::engine::default_artist_settings,
        },
        |_| panic!("invalid deletion IDs must fail before engine effects"),
    );
    for (id, message) in [
        ("invalid", "track IDs require exactly 16 hexadecimal digits"),
        ("0000000000000000", "zero or duplicate track ID"),
    ] {
        for json in [false, true] {
            let mut args = vec!["tool", "delete", id, "--dry-run"];
            if json {
                args.push("--json");
            }
            let cli = Cli::try_parse_from(args).unwrap();
            let error = super::dispatch(cli, &engine, false, None)
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), message);
        }
    }
}

#[test]
fn track_number_cli_is_explicit_and_bounded() {
    let base = [
        "tool",
        "metadata",
        "set",
        "ffffffffffffffff",
        "--snapshot",
        "saved",
        "--journal",
        "journal",
    ];
    assert!(Cli::try_parse_from(base).is_err());
    for number in ["65536", "-1", "1.5"] {
        let mut args = base.to_vec();
        args.extend(["--track-number", number, "--dry-run"]);
        assert!(Cli::try_parse_from(args).is_err(), "{number}");
    }
    // 0 clears the track number.
    for number in [0, 2] {
        let mut args = base.to_vec();
        let text = number.to_string();
        args.extend(["--track-number", &text, "--dry-run"]);
        assert!(matches!(
            Cli::try_parse_from(args).unwrap().command,
            Command::Metadata {
                action: super::MetadataCommand::Set {
                    fields: super::metadata_set::Fields {
                        track_number: Some(n),
                        ..
                    },
                    dry_run: true,
                    ..
                }
            } if n == number
        ));
    }
}

#[test]
fn resume_cli_requires_a_snapshot() {
    let base = [
        "tool",
        "resume",
        "--journal",
        "journal",
        "--trace-dir",
        "new-trace",
    ];
    assert!(Cli::try_parse_from(base).is_err());
    let mut args = base.to_vec();
    args.extend(["--snapshot", "snapshot", "--run-dir", "run"]);
    assert!(matches!(
        Cli::try_parse_from(&args).unwrap().command,
        Command::Resume {
            run_dir: Some(_),
            cancel_prepared: None,
            ..
        }
    ));
    args.extend(["--cancel-prepared", "52"]);
    assert!(Cli::try_parse_from(args).is_err());
}

#[test]
fn replacement_flags_parse_and_exclude_each_other() {
    assert!(matches!(
        Cli::try_parse_from([
            "tool",
            "sync",
            "--replace-library",
            "--yes",
            "--batch-size",
            "25"
        ])
        .unwrap()
        .command,
        Command::Sync {
            replace_library: true,
            replace_changed: false,
            yes: true,
            batch_size: 25,
            ..
        }
    ));
    assert!(matches!(
        Cli::try_parse_from(["tool", "sync", "--replace-changed", "--dry-run"])
            .unwrap()
            .command,
        Command::Sync {
            replace_changed: true,
            dry_run: true,
            yes: false,
            ..
        }
    ));
    assert!(
        Cli::try_parse_from(["tool", "sync", "--replace-changed", "--replace-library"]).is_err()
    );
}

#[test]
fn replace_library_plan_takes_the_whole_selection_policy() {
    let base = [
        "tool",
        "plan",
        "music",
        "--replace-library",
        "--snapshot",
        "snapshot",
    ];
    assert!(Cli::try_parse_from(base).is_ok());
    for flags in [
        vec!["--add-only"],
        vec!["--include", "part"],
        vec!["--exclude", "part"],
        vec!["--recursive"],
    ] {
        let mut args = base.to_vec();
        args.extend(flags.iter().copied());
        // A replacement plan takes the whole selection policy.
        let accepted = flags[0] != "--add-only";
        assert_eq!(Cli::try_parse_from(args).is_ok(), accepted, "{flags:?}");
    }
}

#[test]
fn catalog_cli_defaults_to_csv_stdout_and_help_is_local() {
    assert!(matches!(
        Cli::try_parse_from(["tool", "catalog"]).unwrap().command,
        Command::Catalog {
            output: None,
            trace_dir: None
        }
    ));
    assert_eq!(
        Cli::try_parse_from(["tool", "catalog", "--help"])
            .err()
            .unwrap()
            .kind(),
        clap::error::ErrorKind::DisplayHelp
    );
    assert!(Cli::try_parse_from(["tool", "catalog", "--ping"]).is_err());
    assert!(matches!(
        Cli::try_parse_from([
            "tool",
            "catalog",
            "--output",
            "new.csv",
            "--trace-dir",
            "new-trace"
        ])
        .unwrap()
        .command,
        Command::Catalog {
            output: Some(_),
            trace_dir: Some(_)
        }
    ));
}

#[test]
fn syslog_filter_keeps_sync_services_without_matching_watch_or_batch() {
    for line in [
        "atc[12]: connected",
        "AirTraffic: startup",
        "ATAirlock: asset",
        "medialibraryd: opened",
        "com.apple.Music: player",
    ] {
        assert!(relevant_syslog(line), "missing relevant line: {line}");
    }
    for line in [
        "watchdog: healthy",
        "AppleWatch: connected",
        "batch job complete",
        "notifications: dispatch",
        "cameracaptured(CMCapture)[73] <Notice>: videoeffects/com-apple-Music/reactions-enabled = 0",
        "SpringBoard[12] <Notice>: com.apple.musicrecognition and com.zhiliaoapp.musically",
    ] {
        assert!(!relevant_syslog(line), "irrelevant line: {line}");
    }
}

#[test]
fn wifi_finds_the_phone_first_only_for_commands_that_reach_it() {
    let reaches = |args: &[&str]| {
        let cli = Cli::try_parse_from([&["rustunes", "--wifi"], args].concat()).unwrap();
        super::reaches_phone(&cli.command)
    };
    assert!(reaches(&["snapshot", "/tmp/snapshot"]));
    assert!(reaches(&["sync", "--dry-run"]));
    assert!(reaches(&["push", "/tmp/music"]));
    assert!(reaches(&["pull"]));
    assert!(!reaches(&["config", "library", "/tmp/music"]));
    assert!(reaches(&["clear"]));
    assert!(reaches(&["device", "info"]));
    assert!(!reaches(&["device", "list"]));
    assert!(!reaches(&["scan", "/tmp/music"]));
    assert!(reaches(&["playlist", "list"]));
    assert!(reaches(&["playlist", "update", "Mix", "--add", ID]));
    // A saved snapshot is read from this computer alone.
    assert!(!reaches(&["playlist", "list", "--snapshot", "/tmp/s"]));
    assert!(!reaches(&[
        "playlist",
        "create",
        "Mix",
        "--track",
        ID,
        "--snapshot",
        "/tmp/s",
        "--dry-run",
    ]));
    assert!(!reaches(&["inspect", "/tmp/track.m4a"]));
    for shell in ["bash", "zsh", "fish"] {
        assert!(!reaches(&["completions", shell]));
    }
    let apply = [
        "apply",
        "plan.json",
        "--snapshot",
        "s",
        "--journal",
        "j",
        "--trace-dir",
        "t",
    ];
    assert!(reaches(&apply));
    assert!(!reaches(&[&apply[..], &["--check-only"]].concat()));
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "phones are looked for over Wi-Fi on Linux only"
)]
fn without_wifi_chosen_commands_that_reach_or_list_phones_look_there_when_usb_has_none() {
    let falls_back = |args: &[&str], socket_set: bool| {
        let cli = Cli::try_parse_from([&["rustunes"], args].concat()).unwrap();
        super::falls_back_to_wifi(&cli, socket_set)
    };
    assert!(falls_back(&["sync"], false));
    assert!(falls_back(&["device", "info"], false));
    assert!(falls_back(&["device", "list"], false));
    assert!(falls_back(&["--device", "PHONE", "pull"], false));
    // Chosen Wi-Fi needs no fallback.
    assert!(!falls_back(&["--wifi", "sync"], false));
    assert!(!falls_back(
        &["--wifi-address", "192.0.2.16", "sync"],
        false
    ));
    // An explicit usbmuxd is the only one used.
    assert!(!falls_back(&["sync"], true));
    assert!(!falls_back(&["device", "list"], true));
    // Commands that never reach the phone stay local.
    assert!(!falls_back(&["scan", "/tmp/music"], false));
    assert!(!falls_back(&["config", "library", "/tmp/music"], false));
    for reason in [
        crate::engine::NoUsbPhone::NotListed,
        crate::engine::NoUsbPhone::NoUsbmuxd,
    ] {
        let error = super::not_found(reason, false);
        assert!(error.starts_with("no iPhone connected over USB"), "{error}");
        assert!(error.ends_with("and none found over Wi-Fi"), "{error}");
        // The phone --device names is missing from USB, whatever else is on it.
        let error = super::not_found(reason, true);
        assert!(
            error.starts_with("the iPhone you chose is not connected over USB"),
            "{error}"
        );
        assert!(
            error.ends_with("and it was not found over Wi-Fi"),
            "{error}"
        );
    }
    let error = super::not_found(crate::engine::NoUsbPhone::NoUsbmuxd, false);
    assert!(error.contains(crate::engine::START_USBMUXD), "{error}");
}

#[test]
fn sync_mirrors_the_library_without_a_path_or_a_selection() {
    for extra in [&[][..], &["--dry-run", "--yes"]] {
        let args = [&["tool", "sync"][..], extra].concat();
        assert!(Cli::try_parse_from(args).is_ok(), "{extra:?}");
    }
    // Subfolders only when asked for.
    for (args, expected) in [
        (&["tool", "sync"][..], false),
        (&["tool", "sync", "--recursive"], true),
    ] {
        let Command::Sync { recursive, .. } = Cli::try_parse_from(args).unwrap().command else {
            panic!("expected sync");
        };
        assert_eq!(recursive, expected);
    }
    // Sending a path, a file or a selection is `push`; removing is sync's own.
    for extra in [
        &["music"][..],
        &["--add-only"],
        &["--remove-missing"],
        &["--add-remove"],
        &["--include", "a.m4a"],
        &["--exclude", "a.m4a"],
        &["--no-recursive"],
        &["--include-backups"],
        &["--snapshot", "snapshot"],
    ] {
        let args = [&["tool", "sync"][..], extra].concat();
        assert!(Cli::try_parse_from(args).is_err(), "{extra:?}");
    }
}

#[test]
fn converting_flacs_is_a_setting_not_a_flag() {
    // What `parse` reports for a line clap refuses.
    let refusal = |args: &[&str]| {
        let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
        let error = Cli::command().try_get_matches_from(&args).unwrap_err();
        super::flac_to_alac_replaced(&Cli::command(), &args, error).to_string()
    };
    // The old flag is refused, pointing at the setting, on the three commands
    // that took it; it is in no help or completion script.
    for (command, extra) in [
        ("sync", &[][..]),
        ("push", &[]),
        ("plan", &["--snapshot", "snapshot"]),
    ] {
        let args = [&["tool", command][..], extra].concat();
        assert!(super::adds_songs(
            &Cli::try_parse_from(&args).unwrap().command
        ));
        let error = refusal(&[&args[..], &["--flac-to-alac"]].concat());
        assert!(
            error.contains("`--flac-to-alac` is now a setting")
                && error.contains("rustunes config convert-flac on"),
            "{error}"
        );
        let help = Cli::command()
            .find_subcommand_mut(command)
            .unwrap()
            .render_long_help()
            .to_string();
        assert!(!help.contains("flac-to-alac"), "{command}: {help}");
    }
    for shell in [
        super::completions::Shell::Bash,
        super::completions::Shell::Zsh,
        super::completions::Shell::Fish,
    ] {
        let script = super::completions::script(shell, Cli::command()).unwrap();
        assert!(!script.contains("flac-to-alac"));
    }
    // Elsewhere, or with another mistake on the line, clap's refusal stands.
    for args in [
        &["tool", "pull", "--flac-to-alac"][..],
        &["tool", "sync", "--flac-to-alac", "--no-such-option"],
    ] {
        let error = refusal(args);
        assert!(
            error.contains("unexpected argument '--flac-to-alac'"),
            "{args:?}: {error}"
        );
    }
    for args in [
        &["tool", "config", "flac-to-alac", "on"][..],
        &["tool", "config", "convert-flac", "maybe"],
    ] {
        assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
    }
    let pull = Cli::try_parse_from(["tool", "pull"]).unwrap();
    assert!(!super::adds_songs(&pull.command));
    for (value, expected) in [
        (&["on"][..], Some(true)),
        (&["true"], Some(true)),
        (&["off"], Some(false)),
        (&["false"], Some(false)),
        (&[], None),
    ] {
        let args = [&["tool", "config", "convert-flac"][..], value].concat();
        let Command::Config {
            setting: super::ConfigCommand::ConvertFlac { value: parsed },
        } = Cli::try_parse_from(args).unwrap().command
        else {
            panic!("expected config convert-flac");
        };
        assert_eq!(
            parsed.map(|v| matches!(v, super::OnOff::On)),
            expected,
            "{value:?}"
        );
    }
    let cli = Cli::try_parse_from(["rustunes", "--wifi", "config", "convert-flac", "on"]).unwrap();
    assert!(!super::reaches_phone(&cli.command));
}

/// The convert-flac setting `run_parsed` reads reaches the planner through
/// the commands that plan without the phone: `plan`, both its plan kinds, and
/// `push --snapshot --dry-run` each record it in the plan they save, and
/// leave it out when it is off. (`sync` always reads the phone first.)
#[tokio::test]
async fn the_convert_flac_setting_reaches_the_saved_plan() {
    use crate::engine::state::journal::test_support;
    let t = test_support::Temp::new();
    let (_, state) = test_support::elsewhere_capture(&t);
    let capture = t.0.join("capture");
    let music = t.0.join("music");
    std::fs::create_dir(&music).unwrap();
    std::fs::copy(
        crate::test_fixtures::workspace_root().join("tests/fixtures/tone-flac.flac"),
        music.join("tone.flac"),
    )
    .unwrap();
    // Nothing listens there: a step that reaches for a phone fails.
    let engine = crate::engine::offline_test_engine(&t.0.join("no-usbmuxd"));
    let path = |path: &std::path::Path| path.to_str().unwrap().to_owned();
    let recorded = |plan: &std::path::Path| {
        let plan: serde_json::Value =
            serde_json::from_slice(&std::fs::read(plan).unwrap()).unwrap();
        assert!(plan.get("flac_to_alac").is_none(), "{plan}");
        plan.get("convert_flac").cloned()
    };
    for convert_flac in [false, true] {
        let expected = convert_flac.then_some(serde_json::Value::Bool(true));
        for kind in [None, Some("--replace-library")] {
            let output = t.0.join(format!("plan-{convert_flac}-{}", kind.is_some()));
            let mut args = vec!["tool".to_owned(), "plan".into(), path(&music)];
            args.extend(["--snapshot".into(), path(&capture)]);
            args.extend(["--output".into(), path(&output)]);
            args.extend(kind.map(str::to_owned));
            let cli = Cli::try_parse_from(args).unwrap();
            // A FLAC needs a journal to be added, so the plan holds a
            // conflict; it is saved even so.
            let _ = Box::pin(super::dispatch(cli, &engine, convert_flac, None))
                .await
                .unwrap();
            assert_eq!(recorded(&output), expected, "{kind:?}");
        }
        let runs = state.join(format!("push-{convert_flac}"));
        let cli = Cli::try_parse_from([
            "tool".to_owned(),
            "push".into(),
            path(&music),
            "--snapshot".into(),
            path(&capture),
            "--dry-run".into(),
            "--state-dir".into(),
            path(&runs),
        ])
        .unwrap();
        // The dry run's later checks reach for the phone; the plan is saved
        // before them.
        let _ = Box::pin(super::dispatch(cli, &engine, convert_flac, None)).await;
        let plans: Vec<_> = walk(&runs)
            .into_iter()
            .filter(|file| file.file_name().is_some_and(|name| name == "plan.json"))
            .collect();
        assert_eq!(plans.len(), 1, "{plans:?}");
        assert_eq!(recorded(&plans[0]), expected, "push");
    }
}

/// Every file under `directory`.
fn walk(directory: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(directory).into_iter().flatten() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[test]
fn push_sends_a_path_or_the_library_and_takes_a_selection() {
    let Command::Push { path, .. } = Cli::try_parse_from(["tool", "push"]).unwrap().command else {
        panic!("expected push");
    };
    assert!(path.is_none());
    let args = [
        "tool",
        "push",
        "music",
        "--include",
        "a.m4a",
        "--exclude",
        "b",
        "--snapshot",
        "s",
        "--dry-run",
        "--batch-size",
        "10",
    ];
    let Command::Push {
        path,
        include,
        batch_size,
        dry_run,
        ..
    } = Cli::try_parse_from(args).unwrap().command
    else {
        panic!("expected push");
    };
    assert_eq!(path.as_deref(), Some(std::path::Path::new("music")));
    assert_eq!((include.len(), batch_size, dry_run), (1, 10, true));
    for (args, expected) in [
        (&["tool", "push"][..], false),
        (&["tool", "push", "--recursive"], true),
    ] {
        let Command::Push { recursive, .. } = Cli::try_parse_from(args).unwrap().command else {
            panic!("expected push");
        };
        assert_eq!(recursive, expected);
    }
    // Push never removes or replaces.
    for extra in [
        &["--yes"][..],
        &["--remove-missing"],
        &["--replace-library"],
        &["--replace-changed"],
    ] {
        let args = [&["tool", "push", "music"][..], extra].concat();
        assert!(Cli::try_parse_from(args).is_err(), "{extra:?}");
    }
}

#[test]
fn pull_takes_tracks_into_a_directory_and_config_sets_the_library() {
    assert!(matches!(
        Cli::try_parse_from(["tool", "pull"]).unwrap().command,
        Command::Pull {
            tracks: false,
            into: None,
            recursive: false,
            ..
        }
    ));
    assert!(matches!(
        Cli::try_parse_from(["tool", "pull", "--recursive"])
            .unwrap()
            .command,
        Command::Pull {
            recursive: true,
            ..
        }
    ));
    assert!(matches!(
        Cli::try_parse_from(["tool", "pull", "--tracks", "--into", "dir", "--dry-run"])
            .unwrap()
            .command,
        Command::Pull {
            tracks: true,
            into: Some(_),
            dry_run: true,
            ..
        }
    ));
    assert!(Cli::try_parse_from(["tool", "pull", "--into", "dir"]).is_err());
    assert!(matches!(
        Cli::try_parse_from(["tool", "config", "library", "/music"])
            .unwrap()
            .command,
        Command::Config {
            setting: super::ConfigCommand::Library { directory: Some(_) }
        }
    ));
    assert!(matches!(
        Cli::try_parse_from(["tool", "config", "library"])
            .unwrap()
            .command,
        Command::Config {
            setting: super::ConfigCommand::Library { directory: None }
        }
    ));
    for (args, expected) in [
        (&["album-artist"][..], None),
        (&["album-artist", "tags"], Some("tags")),
        (&["album-artist", "shared"], Some("shared")),
    ] {
        let command = Cli::try_parse_from(["tool", "config"].iter().chain(args))
            .unwrap()
            .command;
        let Command::Config {
            setting: super::ConfigCommand::AlbumArtist { mode },
        } = command
        else {
            panic!("{args:?}");
        };
        let mode =
            mode.map(|m| crate::engine::planning::artists::AlbumArtistMode::from(m).as_str());
        assert_eq!(mode, expected, "{args:?}");
    }
    for bad in [
        &["album-artist", "everyone"][..],
        &["album-artist", "tags", "shared"],
    ] {
        assert!(
            Cli::try_parse_from(["tool", "config"].iter().chain(bad)).is_err(),
            "{bad:?}"
        );
    }
    for (args, expected) in [
        (&["artist-separator"][..], None),
        (&["artist-separator", " & "], Some(" & ")),
        (&["artist-separator", "; "], Some("; ")),
        (&["artist-separator", "- "], Some("- ")),
    ] {
        let command = Cli::try_parse_from(["tool", "config"].iter().chain(args))
            .unwrap()
            .command;
        let Command::Config {
            setting: super::ConfigCommand::ArtistSeparator { text },
        } = command
        else {
            panic!("{args:?}");
        };
        assert_eq!(text.as_deref(), expected, "{args:?}");
    }
}

#[test]
fn plan_takes_each_sync_change_that_removes_tracks() {
    let base = ["tool", "plan", "music", "--snapshot", "snapshot"];
    for flags in [
        &["--replace-library"][..],
        &["--replace-changed"],
        &["--remove-missing"],
        &["--remove-missing", "--add-only"],
        &["--add-remove", "--include", "part"],
    ] {
        let mut args = base.to_vec();
        args.extend(flags);
        assert!(Cli::try_parse_from(&args).is_ok(), "{flags:?}");
    }
    for flags in [
        ["--replace-changed", "--replace-library"],
        ["--replace-changed", "--add-only"],
        ["--remove-missing", "--replace-changed"],
        ["--add-remove", "--replace-library"],
    ] {
        let mut args = base.to_vec();
        args.extend(flags);
        assert!(Cli::try_parse_from(&args).is_err(), "{flags:?}");
    }
}

#[test]
fn a_batch_is_at_most_499_operations_so_one_file_holds_it() {
    let commands: [&[&str]; 6] = [
        &["sync"],
        &["push"],
        &[
            "apply",
            "plan.json",
            "--snapshot",
            "s",
            "--journal",
            "j",
            "--trace-dir",
            "t",
        ],
        &["delete", "0000000000000001"],
        &["prune", "music"],
        &["clear"],
    ];
    for command in commands {
        let parse = |size: &str| {
            let mut args = vec!["tool"];
            args.extend_from_slice(command);
            args.extend(["--batch-size", size]);
            Cli::try_parse_from(args)
        };
        for size in ["1", "499"] {
            assert!(parse(size).is_ok(), "{command:?} {size}");
        }
        for size in ["0", "500", "1000"] {
            assert!(parse(size).is_err(), "{command:?} {size}");
        }
    }
}

#[test]
fn sessions_take_499_operations_by_default() {
    let parse = |args: &[&str]| Cli::try_parse_from(args).unwrap().command;
    assert!(matches!(
        parse(&["tool", "sync"]),
        Command::Sync {
            batch_size: 499,
            ..
        }
    ));
    assert!(matches!(
        parse(&["tool", "push"]),
        Command::Push {
            batch_size: 499,
            ..
        }
    ));
    assert!(matches!(
        parse(&[
            "tool",
            "apply",
            "plan.json",
            "--snapshot",
            "s",
            "--journal",
            "j",
            "--trace-dir",
            "t",
        ]),
        Command::Apply {
            batch_size: 499,
            ..
        }
    ));
    assert!(matches!(
        parse(&["tool", "sync", "--batch-size", "1"]),
        Command::Sync { batch_size: 1, .. }
    ));
    for removal in [
        &["tool", "delete", "0000000000000001"][..],
        &["tool", "prune", "music"],
        &["tool", "clear"],
    ] {
        match parse(removal) {
            Command::Delete { options, .. }
            | Command::Prune { options, .. }
            | Command::Clear { options } => {
                let request = options.into_request(std::path::PathBuf::new());
                assert_eq!(request.batch_size, 499)
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn a_pull_that_could_check_no_cover_asks_for_a_report_instead_of_promising_a_sync() {
    let text = super::pull::covers_text(2, 3, false).unwrap();
    assert!(
        text.contains("3 phone covers could not be proven; the next sync sends them again"),
        "{text}"
    );
    // A sync would be refused the same way, so it is not promised.
    let text = super::pull::covers_text(0, 3, true).unwrap();
    assert!(
        text.starts_with("3 phone covers were not checked: "),
        "{text}"
    );
    assert!(text.contains(crate::engine::COVERS_UNCHECKABLE), "{text}");
    assert!(!text.contains("next sync"), "{text}");
    assert_eq!(super::pull::covers_text(0, 0, true), None);
}

#[tokio::test]
async fn blocked_push_does_not_write_artist_id_tags() {
    use crate::engine::{
        planning::{
            artist_links::{self, AppleMusicArtistId, FoundBy, Outcome, Resolution},
            source_collection,
        },
        state::journal::test_support,
    };
    let t = test_support::Temp::new();
    let (_, state) = test_support::elsewhere_capture(&t);
    let capture = t.0.join("capture");
    let music = t.0.join("music");
    std::fs::create_dir(&music).unwrap();
    let m4a = music.join("song.m4a");
    std::fs::copy(
        crate::test_fixtures::workspace_root().join("tests/fixtures/tone-alac.m4a"),
        &m4a,
    )
    .unwrap();
    // Adding a FLAC without a journal causes a blocking conflict in the plan.
    std::fs::copy(
        crate::test_fixtures::workspace_root().join("tests/fixtures/tone-flac.flac"),
        music.join("blocker.flac"),
    )
    .unwrap();
    let selection = source_collection::select(&music, &Default::default()).unwrap();
    let sources = source_collection::inspect(&selection).unwrap();
    let artists = artist_links::songs(&sources, false);
    assert_eq!(artists.len(), 1);
    let artist_name = artists[0].album_artist.clone();
    let mut resolution = Resolution::default();
    resolution.artists.insert(
        artist_name.clone(),
        Outcome::Linked {
            apple_music_artist_id: AppleMusicArtistId::new(42).unwrap(),
            from: FoundBy::AppleMusic,
        },
    );
    resolution.found_by_lookup.insert(artist_name);
    let links = super::artist_lookup::Linked {
        artists,
        resolution,
    };
    assert_eq!(
        artist_links::tags_to_write(&links.artists, &links.resolution).len(),
        1
    );

    let engine = crate::engine::offline_test_engine(&t.0.join("no-usbmuxd"));
    let cli = Cli::try_parse_from([
        "tool",
        "push",
        music.to_str().unwrap(),
        "--snapshot",
        capture.to_str().unwrap(),
        "--state-dir",
        state.to_str().unwrap(),
    ])
    .unwrap();
    let exit = Box::pin(super::dispatch(cli, &engine, false, Some(links)))
        .await
        .unwrap();
    assert_eq!(exit, std::process::ExitCode::from(3));
    assert_eq!(
        music_protocol::media::artist_id::read(&m4a).unwrap(),
        None,
        "a blocked push must not modify .m4a source files"
    );
}

#[test]
fn config_subcommands_keep_short_about_and_full_long_about() {
    let command = Cli::command();
    let config = command
        .find_subcommand("config")
        .expect("config subcommand");
    let link_artists = config
        .find_subcommand("link-artists")
        .expect("link-artists subcommand");
    let link_about = link_artists
        .get_about()
        .expect("link-artists about")
        .to_string();
    let link_long = link_artists
        .get_long_about()
        .expect("link-artists long_about")
        .to_string();
    assert!(
        link_about.len() <= 160,
        "link-artists about too long ({} chars): {link_about}",
        link_about.len()
    );
    assert!(
        link_long.contains("back up your library folder"),
        "{link_long}"
    );
    assert!(
        link_long.contains("Turning it off stops the lookups"),
        "{link_long}"
    );

    let artist_link = config
        .find_subcommand("artist-link")
        .expect("artist-link subcommand");
    let artist_about = artist_link
        .get_about()
        .expect("artist-link about")
        .to_string();
    let artist_long = artist_link
        .get_long_about()
        .expect("artist-link long_about")
        .to_string();
    assert!(
        artist_about.len() <= 160,
        "artist-link about too long ({} chars): {artist_about}",
        artist_about.len()
    );
    assert!(artist_long.contains("music.apple.com"), "{artist_long}");
    assert!(
        artist_long.contains("list the artists set by hand"),
        "{artist_long}"
    );

    let album_artist = config
        .find_subcommand("album-artist")
        .expect("album-artist subcommand");
    let album_artist_about = album_artist
        .get_about()
        .expect("album-artist about")
        .to_string();
    let album_artist_long = album_artist
        .get_long_about()
        .expect("album-artist long_about")
        .to_string();
    assert!(
        album_artist_about.len() <= 160,
        "album-artist about too long ({} chars): {album_artist_about}",
        album_artist_about.len()
    );
    assert!(
        album_artist_long.contains("one artist they all share"),
        "{album_artist_long}"
    );
    assert!(
        album_artist_long.contains("album-artist tag"),
        "{album_artist_long}"
    );

    let separator = config
        .find_subcommand("artist-separator")
        .expect("artist-separator subcommand");
    let separator_about = separator
        .get_about()
        .expect("artist-separator about")
        .to_string();
    assert!(
        separator_about.len() <= 160,
        "artist-separator about too long ({} chars): {separator_about}",
        separator_about.len()
    );
}

#[test]
fn album_artist_lines_name_the_album_the_artist_and_why() {
    use crate::engine::planning::additive::{AlbumArtistLine, ArtistsPlan};
    use crate::engine::planning::artists::Rule;
    let line = |album: &str, artist: &str, rule, tracks| {
        let paths: Vec<String> = (1..=tracks)
            .map(|n| format!("{album}/{n:02}.m4a"))
            .collect();
        AlbumArtistLine {
            album: album.into(),
            album_artist: artist.into(),
            rule,
            tracks,
            moved: paths.len(),
            moved_paths: paths.clone(),
            paths,
        }
    };
    let plan = ArtistsPlan {
        album_artist: Default::default(),
        separator: "; ".into(),
        albums: vec![
            line("Zq Album", "Zq Main", Rule::Common, 3),
            line("Zq Lone", "Zq Main", Rule::Common, 1),
            line("Zq Joined", "Zq Band", Rule::PhoneAlbum, 2),
            line("Zq Mixed", "Zq Solo", Rule::FirstListed, 1),
        ],
    };
    // Only albums with a track this run adds or updates are shown: not
    // "Zq Quiet", whose tracks the phone has as they should be.
    let mut plan = plan;
    plan.albums
        .push(line("Zq Quiet", "Zq Main", Rule::Common, 2));
    // Shown too: an album whose tracks the group rules leave where they are.
    plan.albums
        .push(line("Zq Waiting", "Zq Band", Rule::Common, 2));
    // Mixed album: a non-moving track is updated while the only moving track
    // is held by group rules; the inline `later` hint must still appear.
    plan.albums.push(AlbumArtistLine {
        album: "Zq Half".into(),
        album_artist: "Zq Band".into(),
        rule: Rule::Common,
        tracks: 2,
        moved: 1,
        paths: vec!["Zq Half/01.m4a".into(), "Zq Half/02.m4a".into()],
        moved_paths: vec!["Zq Half/02.m4a".into()],
    });
    // Mixed album where only the non-moving track is updated and the moving
    // track is already kept (none waiting): no `later` hint.
    plan.albums.push(AlbumArtistLine {
        album: "Zq Settled".into(),
        album_artist: "Zq Band".into(),
        rule: Rule::Common,
        tracks: 2,
        moved: 1,
        paths: vec!["Zq Settled/01.m4a".into(), "Zq Settled/02.m4a".into()],
        moved_paths: vec!["Zq Settled/02.m4a".into()],
    });
    let sent: std::collections::BTreeSet<&str> = [
        "Zq Album/03.m4a",
        "Zq Lone/01.m4a",
        "Zq Joined/01.m4a",
        "Zq Mixed/01.m4a",
        "Zq Half/01.m4a",
        "Zq Settled/01.m4a",
        "Zq Elsewhere/01.m4a",
    ]
    .into();
    let mut out = Vec::new();
    let waiting: std::collections::BTreeSet<&str> =
        ["Zq Waiting/01.m4a", "Zq Waiting/02.m4a", "Zq Half/02.m4a"].into();
    super::write_album_artists(&mut out, &plan, &sent, &waiting).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "ALBUM ARTIST \"Zq Album\": 3 songs under \"Zq Main\", the artist they all list.\n\
         ALBUM ARTIST \"Zq Lone\": 1 song under \"Zq Main\", its artist.\n\
         ALBUM ARTIST \"Zq Joined\": 2 songs under \"Zq Band\", as the album on the phone.\n\
         ALBUM ARTIST \"Zq Mixed\": 1 song under \"Zq Solo\", the first artist listed (the songs share none).\n\
         ALBUM ARTIST \"Zq Waiting\": 2 songs under \"Zq Band\", the artist they all list. The phone keeps them where they are for now; see SKIP below.\n\
         ALBUM ARTIST \"Zq Half\": 2 songs under \"Zq Band\", the artist they all list. The phone keeps them where they are for now; see SKIP below.\n\
         ALBUM ARTIST \"Zq Settled\": 2 songs under \"Zq Band\", the artist they all list.\n"
    );
}

/// A song's number as `library list` prints it.
const ID: &str = "0123456789abcdef";

#[test]
fn a_playlist_change_names_the_whole_list_or_an_edit_of_it() {
    let parses = |args: &[&str]| {
        Cli::try_parse_from([&["tool", "playlist", "update", "Mix"][..], args].concat()).is_ok()
    };
    assert!(parses(&["--track", ID, "--track", "1123456789abcdef"]));
    assert!(parses(&["--tracks-from", "songs.txt", "--rename", "Other"]));
    assert!(parses(&["--add", ID, "--remove", "1123456789abcdef"]));
    for refused in [
        &["--track", ID, "--add", ID][..],
        &["--tracks-from", "songs.txt", "--remove", ID],
        &["--tracks-from", "songs.txt", "--track", ID],
        &["--add", "12"],
        // A saved snapshot only ever plans.
        &["--add", ID, "--snapshot", "saved"],
    ] {
        assert!(!parses(refused), "{refused:?}");
    }
    assert!(parses(&["--add", ID, "--snapshot", "saved", "--dry-run"]));
}
