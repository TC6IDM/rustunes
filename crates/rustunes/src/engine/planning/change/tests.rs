use super::*;
use crate::engine::planning::additive;

fn pin(sha: Option<String>, album_artist: Option<&str>) -> PinnedAddition {
    PinnedAddition {
        source_file_sha256: sha,
        album_artist: album_artist.map(str::to_owned),
    }
}

fn pins() -> Pinned {
    Pinned {
        removals: [0x3e9, 0x3ea].into(),
        replaced_by: [(0x3e9, "a.m4a".to_owned())].into(),
        additions: [
            ("a.m4a".to_owned(), pin(None, None)),
            ("new.mp3".to_owned(), pin(None, None)),
        ]
        .into(),
        updates: [(
            "b.m4a".to_owned(),
            json!({"decision":"update","track_id":"00000000000003eb","changes":[]}),
        )]
        .into(),
    }
}

#[test]
fn actions_round_trip_and_say_whether_they_add_only_or_replace() {
    for action in [
        Action::RemoveMissing,
        Action::AddRemove,
        Action::ReplaceChanged,
        Action::ReplaceLibrary,
    ] {
        assert_eq!(Action::parse(action.as_str()).unwrap(), action);
    }
    assert!(Action::parse("additive_dry_run").is_err());
    assert!(!Action::RemoveMissing.add_only());
    assert!(Action::AddRemove.add_only() && !Action::AddRemove.replaces());
    assert!(Action::ReplaceChanged.replaces() && Action::ReplaceLibrary.replaces());
}

#[test]
fn a_removal_must_select_exactly_the_planned_tracks() {
    let pins = pins();
    pins.check_removals(&[0x3e9, 0x3ea].into()).unwrap();
    let error = pins
        .check_removals(&[0x3e9, 0x3ec].into())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("only in the plan: 00000000000003ea; only now: 00000000000003ec"),
        "{error}"
    );
    assert!(error.contains("nothing was sent"), "{error}");
    assert!(pins.check_removals(&[0x3e9].into()).is_err());
}

#[test]
fn a_replacement_must_pair_each_track_with_its_planned_source() {
    let pins = pins();
    pins.check_replacements(&[("00000000000003e9".into(), "a.m4a".into())])
        .unwrap();
    let error = pins
        .check_replacements(&[("00000000000003e9".into(), "b.m4a".into())])
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("only in the plan: 00000000000003e9 → a.m4a"),
        "{error}"
    );
    assert!(pins.check_replacements(&[]).is_err());
}

#[test]
fn differences_list_at_most_five_entries_a_side() {
    let planned: BTreeSet<String> = (0..8).map(|n| format!("p{n}")).collect();
    let fresh = BTreeSet::new();
    assert_eq!(
        differences(&planned, &fresh),
        "only in the plan: p0, p1, p2, p3, p4 and 3 more"
    );
    assert_eq!(differences(&fresh, &fresh), "the same");
}

fn row(path: &str, decision: Decision) -> additive::SourceDecision {
    additive::SourceDecision {
        relative_path: path.into(),
        managed_audio_replacement: None,
        source_file_bytes: None,
        source_file_sha256: None,
        encoded_audio_sha256: None,
        projected: None,
        mp3: None,
        mp3_insertion: None,
        convert_flac: false,
        apple_music_artist_id: None,
        validation_issues: Vec::new(),
        matches: Vec::new(),
        artwork: ArtworkDecision::NoSourceCoverPreserveExisting,
        native_composer: None,
        decision,
    }
}

fn add() -> Decision {
    let group = || additive::Group {
        id: "00000000000004d2".into(),
        wire_id: "1234".into(),
        status: "new",
    };
    Decision::Add {
        track_id: "00000000000003ff".into(),
        wire_id: "1023".into(),
        album: group(),
        artist: group(),
        path: "iTunes_Control/Music/F00/ABCD.m4a".into(),
        pending_collection_ids: Vec::new(),
        fresh_state_required_before_execution: true,
    }
}

fn year(desired: u32) -> Decision {
    Decision::Update {
        track_id: "00000000000003eb".into(),
        changes: vec![additive::FieldDifference {
            field: "year",
            current: json!(2001),
            desired: json!(desired),
        }],
    }
}

pub(crate) fn sync(rows: Vec<additive::SourceDecision>) -> additive::Plan {
    additive::Plan {
        schema: "rustunes.additive-plan",
        mode: "additive_dry_run",
        preserve_existing_tracks: false,
        convert_flac: false,
        apple_music_artist_ids: Default::default(),
        artists: additive::ArtistsPlan {
            album_artist: Default::default(),
            separator: "; ".into(),
            albums: Vec::new(),
        },
        source_root: "/music".into(),
        selection: additive::SelectionScope {
            base_directory: "/music".into(),
            recursive: true,
            include: BTreeSet::new(),
            exclude: BTreeSet::new(),
            selected_files: rows.len(),
            selected_bytes: 0,
        },
        exclusions: Vec::new(),
        metadata_comparison_scope: additive::MetadataComparisonScope {
            compared_fields: Vec::new(),
            unverified_fields: Vec::new(),
            ascii_case_equivalent_group_fields: Vec::new(),
            container_byte_drift_reported_separately: true,
        },
        device_sha256: String::new(),
        library_sha256: String::new(),
        database_sha256: String::new(),
        wal_sha256: None,
        media_anchor: 1,
        device_track_count: 1,
        journal_blockers: Vec::new(),
        artwork_import_recent_play_resets: Vec::new(),
        artwork_import_recent_skip_resets: Vec::new(),
        sources: rows,
        preserved_unmatched_device_tracks: Vec::new(),
        phone_deletions: 0,
        execution_authorized_by_plan: false,
    }
}

fn sync_pins() -> Pinned {
    Pinned {
        additions: [
            ("a.m4a".to_owned(), pin(Some("aa".repeat(32)), None)),
            ("new.mp3".to_owned(), pin(None, None)),
        ]
        .into(),
        updates: [(
            "b.m4a".to_owned(),
            serde_json::to_value(year(2002)).unwrap(),
        )]
        .into(),
        ..Pinned::default()
    }
}

#[test]
fn the_sync_after_a_removal_must_add_and_update_exactly_the_planned_sources() {
    let pins = sync_pins();
    let a = |sha: &str| {
        let mut row = row("a.m4a", add());
        row.source_file_sha256 = Some(sha.repeat(32));
        row
    };
    pins.check_sync(&sync(vec![
        a("aa"),
        row("new.mp3", add()),
        row("b.m4a", year(2002)),
        row("kept.m4a", Decision::Keep),
        // Left out without holding the rest.
        row(
            "deep.flac",
            Decision::Skip {
                code: "flac_conversion_refused",
                reason: String::new(),
                message: String::new(),
                cause: Default::default(),
            },
        ),
    ]))
    .unwrap();
    // The same path with other bytes is another addition.
    let error = pins
        .check_sync(&sync(vec![
            a("bb"),
            row("new.mp3", add()),
            row("b.m4a", year(2002)),
        ]))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "only in the plan: a.m4a (file aaaaaaaaaaaa); only now: a.m4a (file bbbbbbbbbbbb)"
        ),
        "{error}"
    );
    let error = pins
        .check_sync(&sync(vec![
            a("aa"),
            row("new.mp3", add()),
            row("extra.m4a", add()),
            row("b.m4a", year(2003)),
        ]))
        .unwrap_err()
        .to_string();
    assert!(error.contains("additions: only now: extra.m4a"), "{error}");
    assert!(
        error.contains("updates: only in the plan: b.m4a"),
        "{error}"
    );
    assert!(error.contains("added and updated nothing"), "{error}");
    let error = pins
        .check_sync(&sync(vec![
            a("aa"),
            row("new.mp3", add()),
            row("b.m4a", year(2002)),
            row(
                "c.m4a",
                Decision::Conflict {
                    code: "multiple_existing_audio_matches",
                    message: String::new(),
                },
            ),
        ]))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("now blocked by c.m4a: multiple_existing_audio_matches"),
        "{error}"
    );
    let mut blocked = sync(vec![
        a("aa"),
        row("new.mp3", add()),
        row("b.m4a", year(2002)),
    ]);
    blocked.journal_blockers = vec!["outstanding_prepared_requires_resolution".into()];
    assert!(pins.check_sync(&blocked).is_err());
}

#[test]
fn a_saved_additive_plan_pins_its_additions_and_updates_and_nothing_else() {
    let mut a = row("a.m4a", add());
    a.source_file_sha256 = Some("aa".repeat(32));
    let saved = sync(vec![
        a,
        row("new.mp3", add()),
        row("b.m4a", year(2002)),
        row("kept.m4a", Decision::Keep),
        row(
            "deep.flac",
            Decision::Skip {
                code: "flac_conversion_refused",
                reason: String::new(),
                message: String::new(),
                cause: Default::default(),
            },
        ),
    ]);
    let expected = sync_pins();
    let pins = Pinned::from_additive(&saved).unwrap();
    assert_eq!(pins, expected);
    // The plan's own rows, planned again from fresh state, pass its pins.
    pins.check_sync(&saved).unwrap();
}

#[test]
fn a_saved_plan_pins_its_removals_replacements_additions_and_updates() {
    let removal = |id: &str, replaced_by: Option<&str>| Removal {
        track_id: id.into(),
        title: "T".into(),
        artist: "A".into(),
        album: "L".into(),
        plays: 3,
        skips: 1,
        file_bytes: Some(10),
        cause: if replaced_by.is_some() {
            "audio_changed"
        } else {
            "source_gone"
        },
        missing_source_path: None,
        replaced_by: replaced_by.map(str::to_owned),
        blockers: Vec::new(),
    };
    let addition = |path: &str| Addition {
        relative_path: path.into(),
        file_bytes: Some(10),
        source_file_sha256: None,
        codec: "alac",
        title: None,
        artist: None,
        album_artist: None,
        album: None,
        has_cover: false,
        cover_left_out: None,
        replaces: None,
    };
    let plan = ChangePlan {
        schema: SCHEMA,
        action: Action::ReplaceChanged.as_str(),
        convert_flac: false,
        apple_music_artist_ids: Default::default(),
        artists: sync(Vec::new()).artists,
        source_root: "/music".into(),
        selection: Scope {
            recursive: true,
            include: BTreeSet::new(),
            exclude: BTreeSet::new(),
            selected_files: 2,
        },
        device_sha256: String::new(),
        library_sha256: String::new(),
        database_sha256: String::new(),
        media_anchor: 1,
        device_track_count: 3,
        removals: vec![
            removal("00000000000003e9", Some("a.m4a")),
            removal("00000000000003ea", None),
        ],
        source_path_unknown: Vec::new(),
        additions: vec![addition("a.m4a"), addition("new.mp3")],
        updates: vec![Update {
            relative_path: "b.m4a".into(),
            decision: serde_json::to_value(year(2002)).unwrap(),
        }],
        skipped: Vec::new(),
        pending_covers: Vec::new(),
        untouched_tracks: 0,
        costs: Costs {
            removal_sessions: 1,
            removal_batch_size: DEFAULT_BATCH,
            upload_bytes: 20,
            plays_lost: 6,
            skips_lost: 2,
        },
        order: ["remove", "sync"],
        dependencies: DEPENDENCIES,
        losses: LOSSES,
        blockers: Vec::new(),
        fresh_state_required_before_execution: true,
        execution_authorized_by_plan: false,
    };
    assert!(plan.ready());
    let mut expected = pins();
    expected.updates = sync_pins().updates;
    assert_eq!(plan.pinned().unwrap(), expected);
    // The saved bytes name no identity of a track the sync adds later.
    let saved = serde_json::to_value(&plan).unwrap();
    assert!(saved["additions"][0].get("track_id").is_none());
    assert_eq!(saved["order"], json!(["remove", "sync"]));
}

fn projected(artist: &str, album_artist: Option<&str>) -> additive::ProjectedFields {
    additive::ProjectedFields {
        title: "Song".into(),
        sort_name: "Song".into(),
        comment: None,
        artist: artist.into(),
        album: "Shared".into(),
        album_artist: album_artist.map(str::to_owned),
        grouping_artist: album_artist.unwrap_or(artist).into(),
        genre: None,
        composer: None,
        copyright: None,
        year: None,
        content_rating: None,
        compilation: None,
        track: Some(1),
        track_total: None,
        disc: Some(1),
        disc_total: None,
        sample_rate: 44_100,
        bit_depth: 16,
        channels: 2,
        duration_ticks: 44_100,
        total_time_ms: 1000,
    }
}

#[test]
fn pinned_check_sync_rejects_album_artist_drift() {
    use music_protocol::media::credits::Credits;

    let alac_row = |path: &str, artist: &str, album_artist: Option<&str>| {
        let mut r = row(path, add());
        r.source_file_sha256 = Some("aa".repeat(32));
        r.projected = Some(projected(artist, album_artist));
        r
    };
    let mp3_row = |path: &str, artist: &str, album_artist: Option<&str>| {
        let mut source = music_protocol::media::mpeg::read(Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../music-protocol/tests/fixtures/tone-mp3-vbr.mp3"
        )))
        .unwrap();
        source.credits = Some(Credits {
            artist: artist.into(),
            sort_artist: None,
            album_artist: album_artist.map(str::to_owned),
            sort_album_artist: None,
        });
        let mut r = row(path, add());
        r.source_file_sha256 = Some("bb".repeat(32));
        r.mp3 = Some(source);
        r
    };

    let saved = sync(vec![
        alac_row("a.m4a", "Zq Main; Zq Guest", Some("Zq Main")),
        mp3_row("b.mp3", "Zq Main; Zq Guest", Some("Zq Main")),
    ]);
    let pins = Pinned::from_additive(&saved).unwrap();
    assert_eq!(
        pins.additions["a.m4a"].album_artist.as_deref(),
        Some("Zq Main")
    );
    assert_eq!(
        pins.additions["b.mp3"].album_artist.as_deref(),
        Some("Zq Main")
    );
    pins.check_sync(&saved).unwrap();

    // ALAC addition flips album artist on fresh state: refused.
    let drifted_alac = sync(vec![
        alac_row("a.m4a", "Zq Main; Zq Guest", Some("Zq Guest")),
        mp3_row("b.mp3", "Zq Main; Zq Guest", Some("Zq Main")),
    ]);
    let err = pins.check_sync(&drifted_alac).unwrap_err().to_string();
    assert!(
        err.contains("album artist \"Zq Main\"") && err.contains("album artist \"Zq Guest\""),
        "{err}"
    );

    // Non-ALAC addition flips to ungrouped artist credit: refused.
    let drifted_mp3 = sync(vec![
        alac_row("a.m4a", "Zq Main; Zq Guest", Some("Zq Main")),
        mp3_row("b.mp3", "Zq Main; Zq Guest", None),
    ]);
    let err = pins.check_sync(&drifted_mp3).unwrap_err().to_string();
    assert!(
        err.contains("album artist \"Zq Main\"")
            && err.contains("album artist \"Zq Main; Zq Guest\""),
        "{err}"
    );
}

#[test]
fn add_remove_plan_credits_additions_against_post_removal_phone_albums() {
    use crate::engine::planning::artists::Rule;
    use crate::engine::state::{init_record, journal::test_support};
    use lofty::{
        config::{ParseOptions, WriteOptions},
        file::AudioFile,
        mp4::{Atom, AtomData, AtomIdent, Mp4File},
    };
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    let fixture_alac =
        crate::test_fixtures::workspace_root().join("tests/fixtures/silence-alac.m4a");
    let base_fp = crate::engine::planning::source_reads::fingerprint(&fixture_alac).unwrap();
    let distinct_fp = |seed: u8| {
        let mut fp = base_fp.clone();
        fp.file_bytes = 12345;
        fp.full_file_sha256 = [seed; 32];
        fp.audio.media_sha256 = [seed + 1; 32];
        fp.audio.sha256 = fp.audio.composite_sha256();
        fp
    };
    let retagged_alac = |artist: &str, album: &str| {
        let mut cursor = std::io::Cursor::new(std::fs::read(&fixture_alac).unwrap());
        let mut mp4 = Mp4File::read_from(&mut cursor, ParseOptions::default()).unwrap();
        let ilst = mp4.ilst_mut().unwrap();
        ilst.replace_atom(Atom::new(
            AtomIdent::Fourcc(*b"\xa9ART"),
            AtomData::UTF8(artist.into()),
        ));
        ilst.replace_atom(Atom::new(
            AtomIdent::Fourcc(*b"\xa9alb"),
            AtomData::UTF8(album.into()),
        ));
        let _ = ilst.remove(&AtomIdent::Fourcc(*b"aART")).count();
        mp4.save_to(&mut cursor, WriteOptions::default()).unwrap();
        cursor.into_inner()
    };

    let build_scenario = |name: &str, sql: &str, extra_track_record: bool| -> ChangePlan {
        let base = std::env::temp_dir().join(format!(
            "rustunes-add-remove-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let snap_dir = base.join("snapshot");
        let lib_dir = base.join("library");
        let journal_dir = base.join("journal");
        for dir in [&base, &snap_dir, &snap_dir.join("catalog"), &lib_dir] {
            std::fs::DirBuilder::new().mode(0o700).create(dir).unwrap();
        }
        let database = snap_dir.join("catalog/MediaLibrary.sqlitedb");
        music_protocol::test_support::catalogue::copy_closed_collection_fixture(&database);
        let record = init_record::InitRecord::mint().unwrap();
        let conn = rusqlite::Connection::open(&database).unwrap();
        conn.execute_batch(&format!(
            "UPDATE db_info SET db_pid={}; {sql}",
            record.database_pid as i64
        ))
        .unwrap();
        conn.close().unwrap();

        let catalog =
            music_protocol::catalogue::sqlite::read_snapshot(&database, None, &base).unwrap();
        let device = [0x42u8; 32];
        let prefs = record.prefs("rustunes").unwrap().raw;
        let library = music_protocol::catalogue::identity::parse(&prefs).unwrap();
        let hashes = catalog.source_hashes();
        let fp1 = distinct_fp(0x11);
        let fp2 = distinct_fp(0x21);
        let alac_record =
            |sync_id: u64,
             path: &str,
             fp: &music_protocol::media::fingerprint::SourceFingerprint| {
                let a = &fp.audio;
                json!({
                    "sync_id": format!("{sync_id:016X}"),
                    "afc_path": path,
                    "attributes": {
                        "st_ifmt": "S_IFREG",
                        "st_mtime": "1",
                        "st_size": "12345"
                    },
                    "fingerprint": {
                        "file_bytes": 12345,
                        "full_file_sha256": hex(&fp.full_file_sha256),
                        "audio": {
                            "sha256": hex(&a.sha256),
                            "alac_config_sha256": hex(&a.alac_config_sha256),
                            "sample_sizes_sha256": hex(&a.sample_sizes_sha256),
                            "media_sha256": hex(&a.media_sha256),
                            "timescale": a.timescale,
                            "duration_ticks": a.duration_ticks,
                            "media_bytes": a.media_bytes
                        }
                    }
                })
            };
        let mut records = vec![alac_record(
            -1i64 as u64,
            "iTunes_Control/Music/F39/TEST.m4a",
            &fp1,
        )];
        if extra_track_record {
            records.push(alac_record(
                -2i64 as u64,
                "iTunes_Control/Music/F39/KEEP.m4a",
                &fp2,
            ));
        }
        let index = json!({
            "schema": "rustunes.device-audio-index",
            "complete": true,
            "identity": {
                "device_identifier_sha256": hex(&device),
                "library_identity_sha256": hex(&library.binding_sha256())
            },
            "catalog": {
                "database_sha256": hex(&hashes.database),
                "database_bytes": hashes.database_bytes,
                "wal_sha256": null,
                "wal_bytes": null,
                "persisted_media_anchor": catalog.persisted_media_anchor()
            },
            "track_count": records.len(),
            "total_bytes": 12345 * records.len(),
            "alac_track_count": records.len(),
            "other_track_count": 0,
            "records": records,
            "other_records": [],
            "unfilled_records": [],
            "encoded_audio_kind": "encoded-alac-not-pcm",
            "progress_sha256": hex(&Sha256::digest(b"progress")),
            "completed_unix_time_ns": "1",
            "fresh_prefs_before_after_components_equal": true,
            "atomic_snapshot_claim": false,
            "catalog_metadata": {}
        });
        for file_name in [
            "before-iTunesPrefs",
            "before-iTunesPrefs.plist",
            "after-iTunesPrefs",
            "after-iTunesPrefs.plist",
        ] {
            std::fs::write(snap_dir.join(file_name), &prefs).unwrap();
        }
        std::fs::write(
            snap_dir.join("complete-index.json"),
            serde_json::to_vec(&index).unwrap(),
        )
        .unwrap();
        std::fs::write(snap_dir.join("progress.jsonl"), b"progress").unwrap();
        for entry in std::fs::read_dir(&snap_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .chain([database])
        {
            if entry.is_file() {
                std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o600)).unwrap();
            }
        }
        let saved = snapshot::open(&snap_dir).unwrap();
        let identity = Identity::for_saved_device(device, &library).unwrap();
        let mut journal = Journal::create(&journal_dir, &identity).unwrap();
        let mut content = test_support::alac_content(0x11);
        content.track_pid = -1i64 as u64;
        content.path = "iTunes_Control/Music/F39/TEST.m4a".into();
        content.source = fp1.clone().into();
        test_support::insert_verified(&mut journal, content);
        let canonical_lib = std::fs::canonicalize(&lib_dir).unwrap();
        journal
            .record_source(-1i64 as u64, &canonical_lib.join("gone.m4a"))
            .unwrap();
        // New source on the same album, naming both Zq Main and Zq Guest.
        std::fs::write(
            canonical_lib.join("new.m4a"),
            retagged_alac("Zq Main; Zq Guest", "Shared"),
        )
        .unwrap();

        let engine = Engine::quiet(crate::engine::Config {
            device: Default::default(),
            deadline: None,
            cancelled: std::sync::Arc::default(),
            artists: crate::engine::default_artist_settings,
        });
        let plan = build(
            Action::AddRemove,
            &canonical_lib,
            &SelectionOptions::default(),
            &crate::engine::PlanOptions::default(),
            &saved,
            Some(JournalEvidence {
                journal: &journal,
                identity: &identity,
            }),
            &engine,
        )
        .unwrap();
        // Windows keeps a directory while the journal above has files open in it
        let removed = std::fs::remove_dir_all(&base);
        assert!(removed.is_ok() || cfg!(target_os = "cygwin"));
        plan
    };

    // Case 1: Removing the only track of "Shared" (by "Zq Guest") empties that
    // phone album, so the new track must NOT pick Rule::PhoneAlbum ("Zq Guest");
    // it falls back to Rule::Common ("Zq Main").
    let emptied = build_scenario(
        "emptied",
        "UPDATE album_artist SET album_artist='Zq Guest' WHERE album_artist_pid=21;
         UPDATE album SET album='Shared' WHERE album_pid=31;",
        false,
    );
    assert_eq!(emptied.removals.len(), 1);
    assert_eq!(emptied.additions.len(), 1);
    assert_eq!(
        emptied.additions[0].album_artist.as_deref(),
        Some("Zq Main"),
        "emptied phone album must not trigger phone_album rule"
    );
    assert_eq!(emptied.artists.albums.len(), 1);
    assert_eq!(emptied.artists.albums[0].album_artist, "Zq Main");
    assert_eq!(emptied.artists.albums[0].rule, Rule::Common);
    let emptied_pins = emptied.pinned().unwrap();
    assert_eq!(
        emptied_pins.additions["new.m4a"].album_artist.as_deref(),
        Some("Zq Main")
    );

    // Case 2: Phone holds two "Shared" albums ("Zq Other" slated for removal,
    // "Zq Guest" kept). Removing "Zq Other"'s track disambiguates "Shared" to
    // "Zq Guest", so the new track flips INTO Rule::PhoneAlbum ("Zq Guest").
    let disambiguated = build_scenario(
        "disambiguated",
        "UPDATE album_artist SET album_artist='Zq Other' WHERE album_artist_pid=21;
         UPDATE album_artist SET album_artist='Zq Guest' WHERE album_artist_pid=22;
         UPDATE album SET album='Shared' WHERE album_pid=31;
         UPDATE album SET album='Shared' WHERE album_pid=32;
         INSERT INTO item VALUES(2,8,32,22,41,61,71,51,0,1,1,0,100);
         INSERT INTO item_extra VALUES(2,'Kept Title','KEEP.m4a',147004.0,12345,10,0,2026,NULL,0,0,'Kept Title',NULL);
         INSERT INTO item_store VALUES(2,-2);
         INSERT INTO item_state VALUES(2,0,1,1,1);
         INSERT INTO item_stats VALUES(2,0,0,0,0,0,0,0,0);",
        true,
    );
    assert_eq!(disambiguated.removals.len(), 1);
    assert_eq!(disambiguated.additions.len(), 1);
    assert_eq!(
        disambiguated.additions[0].album_artist.as_deref(),
        Some("Zq Guest"),
        "remaining unambiguous phone album must trigger phone_album rule"
    );
    assert_eq!(disambiguated.artists.albums.len(), 1);
    assert_eq!(disambiguated.artists.albums[0].album_artist, "Zq Guest");
    assert_eq!(disambiguated.artists.albums[0].rule, Rule::PhoneAlbum);
    let disambiguated_pins = disambiguated.pinned().unwrap();
    assert_eq!(
        disambiguated_pins.additions["new.m4a"]
            .album_artist
            .as_deref(),
        Some("Zq Guest")
    );
    // And those pins reject a fresh sync that would file the track under "Zq Main".
    let mut drifted = row("new.m4a", add());
    drifted.source_file_sha256 = disambiguated.additions[0].source_file_sha256.clone();
    drifted.projected = Some(projected("Zq Main; Zq Guest", Some("Zq Main")));
    let err = disambiguated_pins
        .check_sync(&sync(vec![drifted]))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("album artist \"Zq Guest\"") && err.contains("album artist \"Zq Main\""),
        "{err}"
    );
}
