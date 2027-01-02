//! Planning a playlist change against the native fixture.
use super::*;
use crate::engine::verification::sql_tables::{
    Capture,
    reader::{self, Budget},
    tests::Fixture,
};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::PermissionsExt};

/// The ordinary playlists 88 and 89 ("Mix", songs 1 and 2; "Twin") and 90
/// (also "Twin"), 91 made on the iPhone, and 94 holding a song without a
/// number (item 4's is taken away).
const PLAYLISTS: &str = "INSERT INTO container(container_pid,name,is_hidden)VALUES(-3,'Library',1);
    INSERT INTO container(container_pid,sync_id,name,is_src_remote,contained_media_type,keep_local_status)VALUES
        (88,88,'Mix',1,8,2),(89,89,'Twin',1,8,2),(90,90,'Twin',1,8,2),(91,0,'Mine',0,8,2),(94,94,'Odd',1,8,2);
    INSERT INTO container_item(container_item_pid,container_pid,item_pid,position,occurrence_id)VALUES
        (631,88,1,0,'1_0'),(632,88,2,1,'2_0'),(633,89,3,0,'3_0'),(634,90,3,0,'3_0'),(635,91,3,0,'3_0'),(636,94,1,0,'1_0'),(637,94,4,1,'4_0');
    UPDATE item_store SET sync_id=0 WHERE item_pid=4;
    INSERT INTO entity_revision(revision,entity_pid,deleted,class,revision_type)VALUES(5,88,0,1,0),(6,89,0,1,0),(7,90,0,1,0),(8,94,0,1,0);";

fn tables() -> Tables {
    let fixture = Fixture::new();
    fs::set_permissions(&fixture.dir, fs::Permissions::from_mode(0o700)).unwrap();
    Connection::open(&fixture.before)
        .unwrap()
        .execute_batch(PLAYLISTS)
        .unwrap();
    reader::materialize(
        Capture {
            database: &fixture.before,
            database_sha256: Sha256::digest(fs::read(&fixture.before).unwrap()).into(),
            wal: None,
        },
        &fixture.dir.join("sql"),
        &mut Budget::new(),
    )
    .unwrap()
    .tables
}
fn update(playlist: &str, list: ListChange) -> Change {
    Change::Update {
        playlist: playlist.into(),
        rename: None,
        list,
        cover: false,
    }
}
fn edit(add: &[u64], remove: &[u64]) -> ListChange {
    ListChange::Edit {
        add: add.to_vec(),
        remove: remove.to_vec(),
    }
}

#[test]
fn a_change_always_carries_the_whole_list() {
    let tables = tables();
    let list = |change: ListChange| {
        plan(&tables, &update("Mix", change), 500, 1_700_000_000)
            .unwrap()
            .write
            .unwrap()
            .tracks
    };
    // Added at the end, once, and the songs already there stay.
    assert_eq!(list(edit(&[1003, 1001], &[])), [1001, 1002, 1003]);
    assert_eq!(list(edit(&[], &[1001])), [1002]);
    assert_eq!(list(edit(&[1003], &[1001])), [1002, 1003]);
    assert_eq!(
        list(ListChange::Replace(vec![1002, 1003, 1001])),
        [1002, 1003, 1001]
    );
}

#[test]
fn the_plan_says_what_goes_in_and_out_and_nothing_when_all_is_there() {
    let tables = tables();
    let planned = plan(
        &tables,
        &update("0000000000000058", ListChange::Replace(vec![1003, 1002])),
        500,
        7,
    )
    .unwrap();
    assert_eq!(planned.difference(), (vec![1003], vec![1001]));
    let write = planned.write.as_ref().unwrap();
    assert!(!write.new && write.playlist == 88 && write.name == "Mix");
    for same in [
        ListChange::Keep,
        ListChange::Replace(vec![1001, 1002]),
        edit(&[1002], &[1003]),
    ] {
        let planned = plan(&tables, &update("Mix", same), 500, 7).unwrap();
        assert_eq!(planned.write, None);
    }
    // The same question gives the same plan: what was shown is what is sent.
    assert_eq!(
        planned,
        plan(
            &tables,
            &update("Mix", ListChange::Replace(vec![1003, 1002])),
            501,
            7
        )
        .unwrap()
    );
}

#[test]
fn a_new_playlist_gets_the_given_number_and_a_free_name() {
    let tables = tables();
    let create = |name: &str| Change::Create {
        name: name.into(),
        tracks: vec![1002, 1001],
    };
    let planned = plan(&tables, &create("Fresh"), 500, 7).unwrap();
    let write = planned.write.as_ref().unwrap();
    assert!(write.new && write.playlist == 500 && write.created == 7);
    assert_eq!(planned.difference(), (vec![1002, 1001], vec![]));
    let error = plan(&tables, &create("Mix"), 500, 7).unwrap_err();
    assert!(error.to_string().contains("already has a playlist"));
}

#[test]
fn what_would_lose_songs_or_guess_is_refused() {
    let tables = tables();
    let refused = |change: Change| format!("{:#}", plan(&tables, &change, 500, 7).unwrap_err());
    assert!(refused(update("Mix", edit(&[], &[1001, 1002]))).contains("left without songs"));
    assert!(refused(update("Mine", edit(&[1001], &[]))).contains("made on the iPhone"));
    assert!(refused(update("Twin", edit(&[1001], &[]))).contains("2 playlists"));
    assert!(refused(update("Nope", edit(&[1001], &[]))).contains("no playlist"));
    assert!(refused(update("Odd", edit(&[1002], &[]))).contains("without losing them"));
    assert!(refused(update("Mix", edit(&[4242], &[]))).contains("not on the phone"));
}
