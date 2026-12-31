//! Albums that share a sync id, as another program's syncs left them on a real
//! library: read, told apart by row, and never merged or lost.
use crate::catalogue::insert_verification::verify_shared_album_covers;
use crate::test_support::catalogue::modified_collection_catalog;
use std::collections::BTreeSet;

const FIRST: u64 = -1i64 as u64;
const SECOND: u64 = -2i64 as u64;
const SHARED: u64 = -31i64 as u64;

/// Album 33 holds album 31's sync id, a track of its own and its own cover.
const SHARE: &str = "INSERT INTO album VALUES(33,-31,'Another Album',21,0,NULL);
    INSERT INTO item SELECT 2,media_type,33,album_artist_pid,item_artist_pid,genre_id,composer_pid,base_location_id,remote_location_id,track_number,disc_number,is_compilation,composer_order FROM item WHERE item_pid=1;
    INSERT INTO item_extra SELECT 2,title,'TEST2.m4a',total_time_ms,file_size,track_count,disc_count,year,copyright,content_rating,content_rating_level,sort_title,comment FROM item_extra WHERE item_pid=1;
    INSERT INTO item_store VALUES(2,-2);
    INSERT INTO item_state VALUES(2,0,1,1,1);
    INSERT INTO item_stats VALUES(2,0,0,0,0,0,0,0,0);
    INSERT INTO artwork VALUES('500',300,6,0,'aa/00000000000000000000000000000000000000');
    INSERT INTO artwork VALUES('600',300,6,0,'bb/00000000000000000000000000000000000000');
    INSERT INTO artwork_token VALUES(31,'500',300,6,4,0);
    INSERT INTO artwork_token VALUES(33,'600',300,6,4,0);";

#[test]
fn albums_with_one_sync_id_are_read_and_kept_apart() {
    let catalog = modified_collection_catalog(12, SHARE);
    assert_eq!(catalog.shared_album_sync_ids(), &BTreeSet::from([SHARED]));
    assert_eq!(catalog.albums()[&31].live_track_count, 1);
    assert_eq!(catalog.albums()[&33].live_track_count, 1);
    let album = |id| {
        let track = catalog.tracks().iter().find(|t| t.sync_id == id).unwrap();
        track.metadata.album.clone()
    };
    assert_eq!(album(FIRST), "Synthetic Album");
    assert_eq!(album(SECOND), "Another Album");
    // The sync id names neither, so no cover is filed under it.
    assert!(catalog.artwork().album_cache_ids().is_empty());
    assert_eq!(
        catalog
            .artwork()
            .shared_album_cache_ids()
            .iter()
            .map(|(row, cache)| (*row, *cache))
            .collect::<Vec<_>>(),
        [(31, 500), (33, 600)]
    );
}

#[test]
fn a_library_without_them_has_none() {
    let catalog = modified_collection_catalog(12, "");
    assert!(catalog.shared_album_sync_ids().is_empty());
    assert!(catalog.artwork().shared_album_cache_ids().is_empty());
}

#[test]
fn removing_a_track_counts_only_its_own_album() {
    let before = modified_collection_catalog(12, SHARE);
    let projected = before
        .without_tracks(&BTreeSet::from([SECOND]), &before)
        .unwrap();
    assert_eq!(projected.albums()[&31].live_track_count, 1);
    assert_eq!(projected.albums()[&33].live_track_count, 0);
    assert_eq!(
        projected.artwork().shared_album_cache_ids(),
        before.artwork().shared_album_cache_ids()
    );
}

/// The phone may delete the emptied album; the other then has the id alone.
#[test]
fn the_last_album_left_has_its_sync_id_alone() {
    let before = modified_collection_catalog(12, SHARE);
    let after = modified_collection_catalog(
        13,
        "INSERT INTO artwork VALUES('500',300,6,0,'aa/00000000000000000000000000000000000000');
         INSERT INTO artwork VALUES('600',300,6,0,'bb/00000000000000000000000000000000000000');
         INSERT INTO artwork_token VALUES(31,'500',300,6,4,0);
         INSERT INTO artwork_token VALUES(33,'600',300,6,4,0);",
    );
    let projected = before
        .without_tracks(&BTreeSet::from([SECOND]), &after)
        .unwrap();
    assert!(projected.albums() == after.albums());
    assert!(projected.shared_album_sync_ids().is_empty());
    assert_eq!(
        projected.artwork().album_cache_ids(),
        after.artwork().album_cache_ids()
    );
    assert_eq!(
        projected.artwork().orphan_album_cache_ids(),
        after.artwork().orphan_album_cache_ids()
    );
    assert!(projected.artwork().shared_album_cache_ids().is_empty());
}

#[test]
fn a_changed_cover_of_such_an_album_is_noticed() {
    let before = modified_collection_catalog(12, SHARE);
    let after = modified_collection_catalog(
        13,
        &format!("{SHARE} UPDATE artwork_token SET artwork_token='500' WHERE entity_pid=33;"),
    );
    verify_shared_album_covers(&before, &before).unwrap();
    assert!(verify_shared_album_covers(&before, &after).is_err());
}

/// CopyTrans numbers covers from 1; Apple's host and this tool from 100.
#[test]
fn a_cover_numbered_under_100_is_read() {
    let catalog = modified_collection_catalog(
        12,
        "INSERT INTO artwork VALUES('2',300,6,0,'aa/00000000000000000000000000000000000000');
         INSERT INTO artwork_token VALUES(31,'2',300,6,4,0);",
    );
    assert_eq!(catalog.artwork().album_cache_ids()[&SHARED], 2);
    assert!(catalog.artwork().occupied_cache_ids().contains(&2));
}

#[test]
fn a_playlists_own_cover_is_counted_and_takes_no_number() {
    let token = "7d".repeat(32);
    let row = |token: &str, kind: u32| {
        format!("INSERT INTO artwork_token VALUES(81,'{token}',300,{kind},1,0);")
    };
    let catalog = modified_collection_catalog(12, &row(&token, 5));
    assert_eq!(catalog.artwork().unmapped_source300_token_rows(), 1);
    assert!(catalog.artwork().occupied_cache_ids().is_empty());
}
