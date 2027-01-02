//! Full native schema fixtures for writing one playlist.
use super::*;
use crate::catalogue::removal::tests::tables;
use crate::test_support::catalogue::NativeFixture as Fixture;
use rusqlite::Connection;
use std::{fs, os::unix::fs::PermissionsExt};

/// Library container -3, Playback History 77 and a hidden playlist 78; the
/// ordinary playlists 88 (songs 1, 2) and 89 (song 4, not yet evaluated for
/// keeping local); 91 made on the iPhone; the smart playlist 92; the folder
/// 93. Last synced is 8.
const PLAYLISTS: &str = "INSERT INTO container(container_pid,name,is_hidden)VALUES(-3,'Library',1);
    INSERT INTO container(container_pid,name,distinguished_kind,is_hidden)VALUES(77,'Playback History',10000,1),(78,'Hidden',0,1);
    INSERT INTO container(container_pid,sync_id,name,is_src_remote,contained_media_type,keep_local_status,play_order,shuffle_items,date_created,date_modified)VALUES
        (88,88,'Mix',1,8,2,7,1,100,100),(89,89,'Other',1,8,0,1,0,100,100);
    INSERT INTO container(container_pid,sync_id,name,contained_media_type,date_created,date_modified)VALUES(91,0,'Mine',8,750196509.88,750196510.25);
    INSERT INTO container(container_pid,sync_id,name,is_src_remote,smart_criteria)VALUES(92,92,'Smart',1,x'00');
    INSERT INTO container(container_pid,sync_id,name,is_src_remote,smart_is_folder)VALUES(93,93,'Folder',1,1);
    INSERT INTO container_item(container_item_pid,container_pid,item_pid,position,occurrence_id)VALUES
        (500,-3,2,0,''),(631,88,1,0,'1_0'),(632,88,2,1,'2_0'),(641,89,4,0,'4_0'),(651,91,3,0,'3_0');
    INSERT INTO container_item_media_type(container_pid,media_type,count)VALUES(88,8,2),(89,8,1),(91,8,1);
    INSERT INTO container_seed(container_pid,item_pid,seed_order)VALUES(88,0,0),(89,0,0);
    INSERT INTO entity_revision(revision,entity_pid,deleted,class,revision_type)VALUES
        (5,88,0,1,0),(6,88,0,1,1),(7,89,0,1,0),(8,89,0,1,1);
    UPDATE _MLDatabaseProperties SET value='8' WHERE key IN('MLSyncClientLastSyncedRevision','MLArtistHeroImageImportDatabaseRevision');";
const SESSION: &str = "UPDATE _MLDatabaseProperties SET value='11' WHERE key='MLSyncClientSyncAnchor';
    UPDATE _MLDatabaseProperties SET value='9' WHERE key IN('MLSyncClientLastSyncedRevision','MLArtistHeroImageImportDatabaseRevision');
    UPDATE _MLDatabaseProperties SET value='6' WHERE key='MLSyncClientGenerationID';";
/// Playlist 95 "New" with songs 3, 1, as the observed creations left it.
const CREATED: &str = "INSERT INTO container(container_pid,sync_id,name,is_src_remote,contained_media_type,play_order)VALUES(95,95,'New',1,8,1);
    INSERT INTO container_item(container_item_pid,container_pid,item_pid,position,occurrence_id)VALUES(700,95,3,0,'3_0'),(701,95,1,1,'1_0');
    INSERT INTO container_item_media_type(container_pid,media_type,count)VALUES(95,8,2);
    INSERT INTO container_seed(container_pid,item_pid,seed_order)VALUES(95,0,0);
    INSERT INTO entity_revision(revision,entity_pid,deleted,class,revision_type)VALUES(9,95,0,1,0),(11,95,0,1,1);";
/// Playlist 88 with songs 2, 3, 1 under another name.
const UPDATED: &str = "UPDATE container SET name='Mix 2',date_modified=200 WHERE container_pid=88;
    DELETE FROM container_item WHERE container_pid=88;
    INSERT INTO container_item(container_item_pid,container_pid,item_pid,position,occurrence_id)VALUES(632,88,2,0,'2_0'),(710,88,3,1,'3_0'),(631,88,1,2,'1_0');
    UPDATE container_item_media_type SET count=3 WHERE container_pid=88;
    DELETE FROM entity_revision WHERE entity_pid=88 AND class=1;
    INSERT INTO entity_revision(revision,entity_pid,deleted,class,revision_type)VALUES(9,88,0,1,0);";

struct Pair(Fixture);
impl Pair {
    fn new(after: &[&str]) -> Self {
        let fixture = Fixture::new();
        fs::set_permissions(&fixture.dir, fs::Permissions::from_mode(0o700)).unwrap();
        // The fixture's own after state removes a track; start from before.
        fs::copy(&fixture.before, &fixture.after).unwrap();
        for path in [&fixture.before, &fixture.after] {
            Connection::open(path)
                .unwrap()
                .execute_batch(PLAYLISTS)
                .unwrap();
        }
        let after_state = Connection::open(&fixture.after).unwrap();
        for sql in after {
            after_state.execute_batch(sql).unwrap();
        }
        Self(fixture)
    }
    fn tables(&self) -> (Tables, Tables) {
        let dir = &self.0.dir;
        (
            tables(&self.0.before, &dir.join("b")),
            tables(&self.0.after, &dir.join("a")),
        )
    }
}

fn new_playlist() -> PlaylistWrite {
    PlaylistWrite {
        playlist: 95,
        new: true,
        name: "New".into(),
        created: 1_700_000_000,
        modified: 1_700_000_000,
        view: PlaylistView::NEW,
        cover: None,
        tracks: vec![1003, 1001],
    }
}
fn update(tracks: &[u64]) -> PlaylistWrite {
    PlaylistWrite {
        playlist: 88,
        new: false,
        name: "Mix 2".into(),
        tracks: tracks.to_vec(),
        ..new_playlist()
    }
}
fn verify(pair: &Pair, write: &PlaylistWrite) -> Result<PlaylistWriteReceipt> {
    let (before, after) = pair.tables();
    verify_playlist_write(&before, &after, write, 10, None)
}
fn refusal(after: &[&str], write: &PlaylistWrite) -> String {
    format!("{:#}", verify(&Pair::new(after), write).unwrap_err())
}

#[test]
fn the_phones_playlists_are_read_with_their_songs_in_order() {
    let (before, _) = Pair::new(&[]).tables();
    let found = phone_playlists(&before).unwrap();
    let names: Vec<_> = found.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Folder", "Mine", "Mix", "Other", "Smart"]);
    let mix = &found[2];
    assert_eq!((mix.playlist, &mix.tracks[..]), (88, &[1001, 1002][..]));
    assert_eq!(mix.fixed, None);
    assert_eq!(mix.created, 978_307_300);
    // An update sends the view back as the phone holds it.
    assert!(mix.view.shuffle_items && mix.view.play_order == 7);
    assert!(found[0].fixed.unwrap().contains("folder"));
    assert!(found[1].fixed.unwrap().contains("made on the iPhone"));
    // The phone dates its own playlists with a fraction.
    assert_eq!(found[1].created, 978_307_200 + 750_196_509);
    assert!(found[4].fixed.unwrap().contains("smart"));
}

#[test]
fn a_new_playlist_is_verified_with_everything_else_unchanged() {
    let receipt = verify(&Pair::new(&[CREATED, SESSION]), &new_playlist()).unwrap();
    assert_eq!(receipt.members(), 2);
    assert_eq!(receipt.revision, (None, 9));
    assert_eq!(receipt.members_before, 0);
    assert!(receipt.changed_columns.is_empty());
}

#[test]
fn an_update_is_verified_and_says_what_the_phone_changed() {
    let receipt = verify(
        &Pair::new(&[UPDATED, SESSION]),
        &update(&[1002, 1003, 1001]),
    )
    .unwrap();
    assert_eq!((receipt.members_before, receipt.members), (2, 3));
    assert_eq!(receipt.revision, (Some(5), 9));
    assert_eq!(receipt.changed_columns, ["date_modified", "name"]);
}

/// Playlist 95 with its own cover, as a real phone stored it.
const COVERED: &str = "INSERT INTO artwork_token(entity_pid,artwork_token,artwork_source_type,artwork_type,entity_type,artwork_variant_type)VALUES(95,'1223',300,5,1,0);
    INSERT INTO artwork(artwork_token,artwork_source_type,relative_path,artwork_type,artwork_variant_type)VALUES('1223',300,'29/7b',5,0);";

#[test]
fn a_cover_of_its_own_comes_along_and_nobody_elses_changes() {
    let write = PlaylistWrite {
        cover: Some(1223),
        ..new_playlist()
    };
    let receipt = verify(&Pair::new(&[CREATED, SESSION, COVERED]), &write).unwrap();
    assert!(receipt.own_cover);
    // The phone may not ask for it: the playlist is right, only without one.
    assert!(
        !verify(&Pair::new(&[CREATED, SESSION]), &write)
            .unwrap()
            .own_cover
    );
    for other in [
        "INSERT INTO artwork_token(entity_pid,artwork_token,artwork_source_type,artwork_type,entity_type,artwork_variant_type)VALUES(89,'1224',300,5,1,0);",
        "INSERT INTO artwork(artwork_token,artwork_source_type,relative_path,artwork_type,artwork_variant_type)VALUES('1224',300,'29/7c',5,0);",
        // A song with the same picture: then it isn't the playlist's alone.
        "INSERT INTO artwork_token(entity_pid,artwork_token,artwork_source_type,artwork_type,entity_type,artwork_variant_type)VALUES(1,'1223',300,1,0,0);",
    ] {
        let text = refusal(&[CREATED, SESSION, COVERED, other], &write);
        assert!(text.contains("unmodelled"), "{other}: {text}");
    }
}

#[test]
fn another_playlist_may_be_evaluated_meanwhile_but_not_changed() {
    let evaluated = "UPDATE container SET keep_local_status=2 WHERE container_pid=89;
        UPDATE entity_revision SET revision=12 WHERE entity_pid=89 AND revision_type=1;";
    let receipt = verify(&Pair::new(&[CREATED, SESSION, evaluated]), &new_playlist()).unwrap();
    assert_eq!(receipt.keep_local_evaluations.len(), 1);
    for other in [
        "UPDATE container SET name='Changed' WHERE container_pid=89;",
        "DELETE FROM container_item WHERE container_pid=89;",
        "DELETE FROM container_item WHERE container_pid=-3;",
        "UPDATE item_extra SET title='Changed' WHERE item_pid=4;",
        "DELETE FROM item WHERE item_pid=4;",
        "UPDATE container_item SET item_pid=2 WHERE container_pid=91;",
    ] {
        let text = refusal(&[CREATED, SESSION, other], &new_playlist());
        assert!(text.contains("unmodelled"), "{other}: {text}");
    }
}

#[test]
fn a_wrong_list_order_name_or_count_is_refused() {
    let write = new_playlist();
    for (change, expected) in [
        (
            "UPDATE container_item SET position=1-position WHERE container_pid=95;",
            "in their order",
        ),
        (
            "DELETE FROM container_item WHERE container_item_pid=701;",
            "in their order",
        ),
        (
            "UPDATE container SET name='Else' WHERE container_pid=95;",
            "another name",
        ),
        (
            "UPDATE container_item_media_type SET count=3 WHERE container_pid=95;",
            "another song count",
        ),
        (
            "UPDATE entity_revision SET revision=3 WHERE entity_pid=95 AND revision_type=0;",
            "not written by the session",
        ),
    ] {
        // Revision 3 is free once the library's own row that holds it moves.
        let free = match change.contains("revision=3") {
            true => "DELETE FROM entity_revision WHERE revision=3;",
            false => "",
        };
        let text = refusal(&[CREATED, SESSION, free, change], &write);
        assert!(text.contains(expected), "{change}: {text}");
    }
    // With iCloud Music Library on, the phone takes the session and ignores
    // the playlist.
    assert!(refusal(&[SESSION], &write).contains("iCloud Music Library"));
}

#[test]
fn what_cant_be_written_is_refused_before_sending() {
    let (before, _) = Pair::new(&[]).tables();
    let refused = |write: &PlaylistWrite| {
        format!("{:#}", qualify_playlist_write(&before, write).unwrap_err())
    };
    assert!(refused(&update(&[])).contains("without songs"));
    assert!(refused(&update(&[1001, 1001])).contains("twice"));
    assert!(refused(&update(&[1001, 9999])).contains("not on the phone"));
    for (playlist, reason) in [(91, "made on the iPhone"), (92, "smart"), (93, "folder")] {
        let write = PlaylistWrite {
            playlist,
            ..update(&[1001])
        };
        assert!(refused(&write).contains(reason));
    }
    // The library's own container and the hidden ones are not playlists.
    for playlist in [-3i64 as u64, 77, 78, 4242] {
        let write = PlaylistWrite {
            playlist,
            ..update(&[1001])
        };
        assert!(refused(&write).contains("not on the phone"));
    }
    // A new playlist never takes a number that is or was in use.
    for playlist in [88, 91] {
        let write = PlaylistWrite {
            playlist,
            ..new_playlist()
        };
        assert!(refused(&write).contains("already on the phone"));
    }
    assert_eq!(
        qualify_playlist_write(&before, &new_playlist()).unwrap(),
        [3, 1]
    );
}

#[test]
fn a_session_that_did_nothing_is_told_from_one_that_applied() {
    let write = update(&[1002, 1003, 1001]);
    let check = |after: &[&str]| {
        let (before, after) = Pair::new(after).tables();
        playlist_write_not_applied(&before, &after, &write).unwrap()
    };
    assert!(check(&[]));
    assert!(!check(&[UPDATED, SESSION]));
    // The list moved though the anchor did not: not provably unapplied.
    assert!(!check(&[UPDATED]));
}

/// A phone synced for years keeps a revision row for each entity it ever
/// held: 143,230 of them on one with 326 songs.
#[test]
fn a_library_with_a_long_history_can_be_read_and_planned() {
    let fixture = Fixture::new();
    fs::set_permissions(&fixture.dir, fs::Permissions::from_mode(0o700)).unwrap();
    let c = Connection::open(&fixture.before).unwrap();
    c.execute_batch(PLAYLISTS).unwrap();
    c.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<150000)
         INSERT INTO entity_revision(revision,entity_pid,deleted,class,revision_type)
         SELECT i+100,i+100000,1,0,0 FROM n;
         UPDATE _MLDatabaseProperties SET value='150100' WHERE key IN('MLSyncClientLastSyncedRevision','MLArtistHeroImageImportDatabaseRevision');",
    )
    .unwrap();
    drop(c);
    let read = tables(&fixture.before, &fixture.dir.join("b"));
    assert_eq!(phone_playlists(&read).unwrap().len(), 5);
    assert_eq!(
        qualify_playlist_write(&read, &new_playlist()).unwrap(),
        [3, 1]
    );
}
