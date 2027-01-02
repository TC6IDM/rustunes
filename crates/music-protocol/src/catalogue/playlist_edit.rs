//! Pure encoder and decoder for a session that writes one ordinary playlist:
//! `update_db_info`, then one `insert_playlist` (a new playlist) or
//! `update_playlist` (an existing one), always with the complete ordered member
//! list. No operation adds, removes or moves a single member (docs/02 §10).
//!
//! The bytes prove nothing. The caller chooses an eligible playlist from a
//! fresh capture and verifies the complete after state
//! (`removal::verify_playlist_write`).
use super::mutation::{CatalogIdentity, db_info_update, envelope};
use crate::catalogue::sqlite::Catalog;
use anyhow::{Context, Result, bail, ensure};
use plist::{Dictionary, Value};
use std::{
    collections::BTreeSet,
    io::Cursor,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Most members one playlist may be sent with.
pub const MAX_MEMBERS: usize = 10_000;
const MAX_NAME_BYTES: usize = 255;

/// How the Music app shows and plays a playlist. An update sends what the
/// phone holds, so it changes none of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaylistView {
    pub play_order: u64,
    pub album_field_order: u64,
    pub repeat_mode: u64,
    pub is_reversed: bool,
    pub shuffle_items: bool,
    pub has_been_shuffled: bool,
}

impl PlaylistView {
    /// A new playlist in its own order, as Apple's sessions send it.
    pub const NEW: Self = Self {
        play_order: 1,
        album_field_order: 0,
        repeat_mode: 0,
        is_reversed: false,
        shuffle_items: false,
        has_been_shuffled: false,
    };
}

/// One playlist as it shall be afterwards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistWrite {
    /// The container's sync id, which equals its row id.
    pub playlist: u64,
    /// `insert_playlist` instead of `update_playlist`.
    pub new: bool,
    pub name: String,
    /// Whole seconds since 1970, as Apple's container dates are.
    pub created: u64,
    pub modified: u64,
    pub view: PlaylistView,
    /// Every member's `item_store.sync_id`, in order.
    pub tracks: Vec<u64>,
    /// The number of the cover this session sends for it, which makes the
    /// phone ask for the picture; None says nothing about a cover.
    pub cover: Option<u32>,
}

/// A usable playlist name: nonempty, bounded, without control characters.
pub fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty(),
        "a playlist needs a name that isn't empty"
    );
    ensure!(
        name.len() <= MAX_NAME_BYTES,
        "the playlist name is longer than {MAX_NAME_BYTES} bytes"
    );
    ensure!(
        !name.chars().any(char::is_control),
        "the playlist name holds a control character"
    );
    Ok(())
}

/// Wire-level checks shared by both directions. Whether the playlist may be
/// written and holds these tracks is the verifier's decision.
pub fn validate(write: &PlaylistWrite) -> Result<()> {
    ensure!(write.playlist != 0, "the playlist's number is zero");
    validate_name(&write.name)?;
    ensure!(
        !write.tracks.is_empty(),
        "a playlist is never written without songs"
    );
    ensure!(
        write.tracks.len() <= MAX_MEMBERS,
        "a playlist is written with at most {MAX_MEMBERS} songs"
    );
    let mut seen = BTreeSet::new();
    for track in &write.tracks {
        ensure!(*track != 0, "a song's number is zero");
        ensure!(
            seen.insert(*track),
            "song {track:016x} is in the list twice; a playlist can hold a song once"
        );
    }
    Ok(())
}

/// The operation file of the session, for the catalogue it was planned on.
pub fn encode(catalog: &Catalog, write: &PlaylistWrite, timestamp: SystemTime) -> Result<Vec<u8>> {
    let identity = CatalogIdentity {
        database: catalog.database_pid(),
        primary_container: catalog.primary_container_pid(),
        anchor: catalog.persisted_media_anchor(),
    };
    encode_for(
        &identity,
        write,
        timestamp.duration_since(UNIX_EPOCH)?.as_secs(),
    )
}

fn encode_for(identity: &CatalogIdentity, write: &PlaylistWrite, seconds: u64) -> Result<Vec<u8>> {
    validate(write)?;
    ensure!(
        identity.database != 0 && identity.primary_container != 0,
        "missing current catalog identity"
    );
    ensure!(
        write.playlist != identity.primary_container,
        "the library's own playlist is never written"
    );
    let mut container = Dictionary::new();
    if let Some(cover) = write.cover {
        ensure!(cover != 0, "a cover's number is zero");
        container.insert("artwork_cache_id".into(), u64::from(cover).into());
    }
    container.insert("date_created".into(), date(write.created)?);
    container.insert("date_modified".into(), date(write.modified)?);
    container.insert("name".into(), write.name.as_str().into());
    let view = &write.view;
    let mut container_ui = Dictionary::new();
    container_ui.insert("album_field_order".into(), view.album_field_order.into());
    container_ui.insert("has_been_shuffled".into(), view.has_been_shuffled.into());
    container_ui.insert("is_reversed".into(), view.is_reversed.into());
    container_ui.insert("play_order".into(), view.play_order.into());
    container_ui.insert("repeat_mode".into(), view.repeat_mode.into());
    container_ui.insert("shuffle_items".into(), view.shuffle_items.into());
    let members = write.tracks.iter().map(|t| (*t as i64).into()).collect();
    let mut playlist = Dictionary::new();
    playlist.insert("container".into(), Value::Dictionary(container));
    playlist.insert("container_ui".into(), Value::Dictionary(container_ui));
    playlist.insert("item_to_container".into(), Value::Array(members));
    playlist.insert("operation".into(), kind(write.new).into());
    playlist.insert("pid".into(), (write.playlist as i64).into());
    envelope(
        identity
            .anchor
            .checked_add(1)
            .context("Media anchor exhausted")?,
        UNIX_EPOCH + Duration::from_secs(seconds),
        vec![db_info_update(identity), Value::Dictionary(playlist)],
    )
}

fn kind(new: bool) -> &'static str {
    match new {
        true => "insert_playlist",
        false => "update_playlist",
    }
}

fn date(seconds: u64) -> Result<Value> {
    let at = UNIX_EPOCH
        .checked_add(Duration::from_secs(seconds))
        .filter(|_| seconds < 1 << 40)
        .context("playlist date out of range")?;
    Ok(Value::Date(at.into()))
}

/// What an operation file writes, and the revision it asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub database_pid: u64,
    pub primary_container_pid: u64,
    pub revision: u32,
    pub write: PlaylistWrite,
}

/// Whether an operation file writes a playlist, by its second operation.
pub fn is_playlist_write(bytes: &[u8]) -> bool {
    let Ok(value) = Value::from_reader(Cursor::new(bytes)) else {
        return false;
    };
    value
        .as_dictionary()
        .and_then(|root| root.get("operations")?.as_array()?.get(1)?.as_dictionary())
        .and_then(|operation| operation.get("operation")?.as_string())
        .is_some_and(|name| name == kind(true) || name == kind(false))
}

/// The exact inverse of `encode`: bytes it would not write are refused.
pub fn decode(bytes: &[u8]) -> Result<Decoded> {
    ensure!(
        bytes.starts_with(b"bplist00"),
        "playlist operation is not a binary plist"
    );
    let value = Value::from_reader(Cursor::new(bytes)).context("playlist operation plist")?;
    let root = value.as_dictionary().context("playlist operation root")?;
    let revision = get(root, "revision")?
        .as_unsigned_integer()
        .and_then(|v| u32::try_from(v).ok())
        .context("playlist operation revision")?;
    let operations = get(root, "operations")?
        .as_array()
        .context("playlist operation list")?;
    let [database, playlist] = operations.as_slice() else {
        bail!("a playlist session holds two operations");
    };
    let database = database.as_dictionary().context("update_db_info")?;
    let db_info = dictionary(database, "db_info")?;
    let playlist = playlist.as_dictionary().context("playlist operation")?;
    let container = dictionary(playlist, "container")?;
    let ui = dictionary(playlist, "container_ui")?;
    let operation = get(playlist, "operation")?
        .as_string()
        .context("playlist operation name")?;
    let write = PlaylistWrite {
        playlist: pid(playlist, "pid")?,
        new: operation == kind(true),
        name: get(container, "name")?
            .as_string()
            .context("playlist name")?
            .to_owned(),
        created: seconds(container, "date_created")?,
        modified: seconds(container, "date_modified")?,
        view: PlaylistView {
            play_order: number(ui, "play_order")?,
            album_field_order: number(ui, "album_field_order")?,
            repeat_mode: number(ui, "repeat_mode")?,
            is_reversed: flag(ui, "is_reversed")?,
            shuffle_items: flag(ui, "shuffle_items")?,
            has_been_shuffled: flag(ui, "has_been_shuffled")?,
        },
        tracks: get(playlist, "item_to_container")?
            .as_array()
            .context("playlist members")?
            .iter()
            .map(|v| v.as_signed_integer().map(|v| v as u64))
            .collect::<Option<_>>()
            .context("a playlist member is not a signed 64-bit integer")?,
        cover: container
            .get("artwork_cache_id")
            .map(|v| {
                v.as_unsigned_integer()
                    .and_then(|v| u32::try_from(v).ok())
                    .context("playlist cover number")
            })
            .transpose()?,
    };
    let identity = CatalogIdentity {
        database: pid(database, "pid")?,
        primary_container: pid(db_info, "primary_container_pid")?,
        anchor: revision.checked_sub(1).context("playlist revision zero")?,
    };
    // Every key, order and value the encoder does not write differs here.
    ensure!(
        encode_for(&identity, &write, seconds(root, "timestamp")?)? == bytes,
        "the playlist operation is not one this version writes"
    );
    Ok(Decoded {
        database_pid: identity.database,
        primary_container_pid: identity.primary_container,
        revision,
        write,
    })
}

fn get<'a>(from: &'a Dictionary, key: &str) -> Result<&'a Value> {
    from.get(key)
        .with_context(|| format!("playlist operation has no {key}"))
}
fn dictionary<'a>(from: &'a Dictionary, key: &str) -> Result<&'a Dictionary> {
    get(from, key)?
        .as_dictionary()
        .with_context(|| format!("playlist operation {key} is not a dictionary"))
}
fn pid(from: &Dictionary, key: &str) -> Result<u64> {
    get(from, key)?
        .as_signed_integer()
        .map(|v| v as u64)
        .with_context(|| format!("playlist operation {key} is not a signed 64-bit integer"))
}
fn number(from: &Dictionary, key: &str) -> Result<u64> {
    get(from, key)?
        .as_unsigned_integer()
        .with_context(|| format!("playlist operation {key} is not a number"))
}
fn flag(from: &Dictionary, key: &str) -> Result<bool> {
    get(from, key)?
        .as_boolean()
        .with_context(|| format!("playlist operation {key} is not a boolean"))
}
fn seconds(from: &Dictionary, key: &str) -> Result<u64> {
    let date = get(from, key)?
        .as_date()
        .with_context(|| format!("playlist operation {key} is not a date"))?;
    Ok(SystemTime::from(date).duration_since(UNIX_EPOCH)?.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> CatalogIdentity {
        CatalogIdentity {
            database: 0xF123_4567_89AB_CDEF,
            primary_container: 0xFFFF_FFFF_FFFF_FFF5,
            anchor: 12,
        }
    }
    fn write(new: bool) -> PlaylistWrite {
        PlaylistWrite {
            playlist: 0x8000_0000_0000_0042,
            new,
            name: "Été 🎧".into(),
            created: 1_700_000_000,
            modified: 1_700_000_600,
            view: PlaylistView::NEW,
            cover: None,
            tracks: vec![0xFFFF_FFFF_FFFF_FFFF, 7, 3],
        }
    }

    #[test]
    fn a_new_playlist_has_the_observed_shape() {
        let bytes = encode_for(&identity(), &write(true), 1_700_000_601).unwrap();
        let value = Value::from_reader(Cursor::new(&bytes)).unwrap();
        let root = value.as_dictionary().unwrap();
        assert_eq!(root["revision"].as_unsigned_integer(), Some(13));
        let operations = root["operations"].as_array().unwrap();
        assert_eq!(operations.len(), 2);
        let first = operations[0].as_dictionary().unwrap();
        assert_eq!(first["operation"].as_string(), Some("update_db_info"));
        let playlist = operations[1].as_dictionary().unwrap();
        let keys = |d: &Dictionary| {
            let mut keys: Vec<_> = d.keys().cloned().collect();
            keys.sort();
            keys
        };
        assert_eq!(
            keys(playlist),
            [
                "container",
                "container_ui",
                "item_to_container",
                "operation",
                "pid"
            ]
        );
        assert_eq!(playlist["operation"].as_string(), Some("insert_playlist"));
        // Ids keep their bits: an unsigned one may travel as a negative.
        assert_eq!(
            playlist["pid"].as_signed_integer(),
            Some(0x8000_0000_0000_0042u64 as i64)
        );
        let members: Vec<_> = playlist["item_to_container"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_signed_integer().unwrap())
            .collect();
        assert_eq!(members, [-1, 7, 3]);
        assert_eq!(
            keys(playlist["container"].as_dictionary().unwrap()),
            ["date_created", "date_modified", "name"]
        );
    }

    #[test]
    fn decode_is_the_exact_inverse() {
        for new in [true, false] {
            let bytes = encode_for(&identity(), &write(new), 1_700_000_601).unwrap();
            assert!(is_playlist_write(&bytes));
            let decoded = decode(&bytes).unwrap();
            assert_eq!(decoded.write, write(new));
            assert_eq!(decoded.revision, 13);
            assert_eq!(decoded.database_pid, identity().database);
        }
    }

    #[test]
    fn a_cover_goes_by_its_number_and_comes_back() {
        let with = PlaylistWrite {
            cover: Some(1223),
            ..write(false)
        };
        let bytes = encode_for(&identity(), &with, 1_700_000_601).unwrap();
        let value = Value::from_reader(Cursor::new(&bytes)).unwrap();
        let operation = value.as_dictionary().unwrap()["operations"]
            .as_array()
            .unwrap()[1]
            .clone();
        let container = &operation.as_dictionary().unwrap()["container"];
        assert_eq!(
            container.as_dictionary().unwrap()["artwork_cache_id"].as_unsigned_integer(),
            Some(1223)
        );
        assert_eq!(decode(&bytes).unwrap().write, with);
        let none = PlaylistWrite {
            cover: Some(0),
            ..write(false)
        };
        assert!(encode_for(&identity(), &none, 1).is_err());
    }

    #[test]
    fn an_operation_with_anything_more_is_refused() {
        let bytes = encode_for(&identity(), &write(true), 1_700_000_601).unwrap();
        let mut value = Value::from_reader(Cursor::new(&bytes)).unwrap();
        value.as_dictionary_mut().unwrap()["operations"]
            .as_array_mut()
            .unwrap()[1]
            .as_dictionary_mut()
            .unwrap()
            .insert("is_hidden".into(), true.into());
        let mut changed = Vec::new();
        value.to_writer_binary(&mut changed).unwrap();
        assert!(is_playlist_write(&changed));
        assert!(decode(&changed).is_err());
        let deletion =
            crate::catalogue::mutation::prepare_playlists(identity(), &[5], UNIX_EPOCH).unwrap();
        assert!(!is_playlist_write(&deletion));
        assert!(decode(&deletion).is_err());
    }

    #[test]
    fn empty_doubled_and_nameless_lists_are_refused() {
        let refused = |change: fn(&mut PlaylistWrite)| {
            let mut w = write(true);
            change(&mut w);
            encode_for(&identity(), &w, 1).unwrap_err().to_string()
        };
        assert!(refused(|w| w.tracks.clear()).contains("without songs"));
        assert!(refused(|w| w.tracks.push(7)).contains("twice"));
        assert!(refused(|w| w.tracks.push(0)).contains("zero"));
        assert!(refused(|w| w.name = "  ".into()).contains("isn't empty"));
        assert!(refused(|w| w.name = "a\nb".into()).contains("control"));
        assert!(refused(|w| w.name = "é".repeat(200)).contains("longer"));
        assert!(refused(|w| w.playlist = 0xFFFF_FFFF_FFFF_FFF5).contains("library's own"));
    }
}
