//! Writing one ordinary playlist: what the phone holds of it before, and the
//! complete SQL effect of its session (docs/05 §4).
//!
//! The effect of `insert_playlist` was observed; of `update_playlist` it is
//! known that the phone takes the complete list (docs/02 §10.2), not what it
//! writes row by row; its code builds the same import item. So the
//! written playlist's own rows are held to what was asked for (name, members in
//! order, media count, seed, revisions), and the columns the phone changed by
//! itself are reported, not modelled. Every other row of every table is held
//! exactly to its before state, with the session's known side effects:
//!
//! * the four sync properties, a `sort_map` row for a name new to the library,
//!   recent play and skip counters that reset, and the phone's own entries
//!   filled in, as in every session;
//! * another ordinary playlist still at keep_local_status 0 that the phone
//!   evaluates meanwhile (0 to 2, with a new membership revision).
use super::{
    ANCHOR, BetweenRuns, GENERATION, HERO, LAST_SYNCED, Representative, StrayRows, Tables,
    absorb_stray_rows, decimal, fill_phone_entries, phone_entry_file_note, playlists, property,
    property_changes, recent_counter_resets, stray_window, table, take_covered_moves,
    track_with_sync_id,
};
use crate::catalogue::playlist_edit::{PlaylistView, PlaylistWrite, validate};
use crate::catalogue::sqlite::tables::{Cell, Row, values as typed};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// The tables that hold a playlist's own rows, by `container_pid`; its
/// revisions are in `entity_revision` by class.
const OWN: [&str; 4] = [
    "container",
    "container_item",
    "container_item_media_type",
    "container_seed",
];
const MUSIC: i64 = 8;
/// Apple's container dates count from 2001.
const EPOCH_2001: i64 = 978_307_200;

/// One playlist as the phone holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhonePlaylist {
    pub playlist: u64,
    pub name: String,
    /// The members' sync ids, in order; 0 for one without.
    pub tracks: Vec<u64>,
    pub view: PlaylistView,
    /// Whole seconds since 1970.
    pub created: u64,
    /// The number of its own cover; None when the phone makes one of its songs'.
    pub cover: Option<String>,
    /// Why a computer can't change it, in a sentence; None when it can.
    pub fixed: Option<&'static str>,
}

/// Every playlist a person can see: the library container, the phone's
/// built-in ones and hidden ones are left out. By name, then number.
pub fn phone_playlists(tables: &Tables) -> Result<Vec<PhonePlaylist>> {
    let containers = table(tables, "container")?;
    let ordinary = playlists::ordinary(tables)?;
    let mut primary = BTreeSet::new();
    let info = table(tables, "db_info")?;
    for row in info.rows.keys() {
        primary.insert(typed::int(info, row, "primary_container_pid")?);
    }
    let mut numbers = BTreeMap::new();
    let store = table(tables, "item_store")?;
    for row in store.rows.keys() {
        numbers.insert(
            typed::int(store, row, "item_pid")?,
            typed::int(store, row, "sync_id")? as u64,
        );
    }
    let mut members: BTreeMap<i64, Vec<(i64, i64)>> = BTreeMap::new();
    let items = table(tables, "container_item")?;
    for row in items.rows.keys() {
        members
            .entry(typed::int(items, row, "container_pid")?)
            .or_default()
            .push((
                typed::int(items, row, "position")?,
                typed::int(items, row, "item_pid")?,
            ));
    }
    let mut covers = BTreeMap::new();
    if let Some(tokens) = tables.get("artwork_token") {
        for row in tokens.rows.keys() {
            if typed::int(tokens, row, "entity_type")? == PLAYLIST_COVER {
                let token = match &row[tokens.column("artwork_token")?] {
                    Cell::Text(token) => token.clone(),
                    Cell::Integer(token) => token.to_string(),
                    other => anyhow::bail!("a playlist's cover has no number: {other:?}"),
                };
                covers.insert(typed::int(tokens, row, "entity_pid")?, token);
            }
        }
    }
    let mut found = Vec::new();
    for row in containers.rows.keys() {
        let int = |key: &str| typed::int(containers, row, key);
        let pid = int("container_pid")?;
        if primary.contains(&pid) || int("distinguished_kind")? != 0 || int("is_hidden")? != 0 {
            continue;
        }
        let mut list = members.remove(&pid).unwrap_or_default();
        list.sort_unstable();
        let fixed = if ordinary.contains(&pid) {
            None
        } else if int("smart_is_folder")? != 0 {
            Some("it is a folder of playlists")
        } else if *containers.at(row, "smart_criteria")? != Cell::Null {
            Some("it is a smart playlist, which fills itself")
        } else if int("sync_id")? == 0 {
            Some("it was made on the iPhone, and only the iPhone can change those")
        } else {
            Some("it isn't an ordinary playlist that a computer put there")
        };
        found.push(PhonePlaylist {
            playlist: pid as u64,
            name: containers.at(row, "name")?.text()?.to_owned(),
            tracks: list
                .iter()
                .map(|(_, item)| numbers.get(item).copied().unwrap_or(0))
                .collect(),
            view: PlaylistView {
                play_order: int("play_order")?.try_into().unwrap_or(1),
                album_field_order: int("album_field_order")?.try_into().unwrap_or(0),
                repeat_mode: int("repeat_mode")?.try_into().unwrap_or(0),
                is_reversed: int("is_reversed")? != 0,
                shuffle_items: int("shuffle_items")? != 0,
                has_been_shuffled: int("has_been_shuffled")? != 0,
            },
            created: whole_seconds(containers.at(row, "date_created")?)?
                .checked_add(EPOCH_2001)
                .and_then(|at| at.try_into().ok())
                .context("playlist creation date out of range")?,
            cover: covers.remove(&pid),
            fixed,
        });
    }
    found.sort_by(|a, b| (&a.name, a.playlist).cmp(&(&b.name, b.playlist)));
    Ok(found)
}

/// A container's date: whole when a computer sent it, with a fraction on a
/// playlist made on the phone.
fn whole_seconds(date: &Cell) -> Result<i64> {
    match date {
        Cell::Integer(at) => Ok(*at),
        Cell::Real(bits) => {
            let at = f64::from_bits(*bits);
            ensure!(at.abs() < 1e12, "playlist date out of range");
            Ok(at.floor() as i64)
        }
        _ => bail!("playlist date is not a number"),
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct PlaylistWriteReceipt {
    schema: &'static str,
    playlist_pid: i64,
    new: bool,
    members_before: usize,
    members: usize,
    /// The live revision before (an update) and after.
    revision: (Option<i64>, i64),
    /// The playlist has a cover of its own after the session.
    own_cover: bool,
    /// Columns of the playlist's own row that differ from before an update.
    changed_columns: Vec<String>,
    new_sort_name: bool,
    keep_local_evaluations: Vec<playlists::KeepLocalEvaluation>,
    property_changes: BTreeMap<&'static str, (String, String)>,
    recent_counter_resets: Vec<i64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    filled_phone_entries: Vec<i64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    covered_representatives: Vec<Representative>,
    #[serde(skip_serializing_if = "StrayRows::is_empty")]
    stray_rows: StrayRows,
    #[serde(skip_serializing_if = "Option::is_none")]
    between_runs_playback: Option<serde_json::Value>,
}

impl PlaylistWriteReceipt {
    pub fn members(&self) -> usize {
        self.members
    }
}

/// Before-only qualification, run before sending and again at verification.
/// Returns the members' item ids, in order.
pub fn qualify_playlist_write(before: &Tables, write: &PlaylistWrite) -> Result<Vec<i64>> {
    validate(write)?;
    let pid = write.playlist as i64;
    let containers = table(before, "container")?;
    if write.new {
        for key in ["container_pid", "sync_id"] {
            ensure!(
                typed::absent(containers, key, Cell::Integer(pid))?,
                "the new playlist's number {pid} is already on the phone"
            );
        }
        // A deleted playlist leaves its tombstone and its media count behind.
        ensure!(
            class_rows(before, pid)?.is_empty() && own_rows(before, pid)?.is_empty(),
            "the new playlist's number {pid} was used before"
        );
    } else {
        let playlist = phone_playlists(before)?
            .into_iter()
            .find(|p| p.playlist == write.playlist)
            .with_context(|| format!("playlist {:016x} is not on the phone", write.playlist))?;
        if let Some(reason) = playlist.fixed {
            bail!("playlist {:?} can't be changed: {reason}", playlist.name);
        }
        for row in containers.rows.keys() {
            ensure!(
                typed::int(containers, row, "parent_pid")? != pid,
                "playlist {:?} holds another playlist",
                playlist.name
            );
        }
        let row = containers.one("container_pid", pid)?;
        ensure!(
            matches!(
                typed::int(containers, row, "contained_media_type")?,
                0 | MUSIC
            ),
            "playlist {:?} holds more than music",
            playlist.name
        );
        ensure!(
            playlists::own_revisions(before, pid)?.contains_key(&0),
            "playlist {:?} has no live revision",
            playlist.name
        );
    }
    for key in [ANCHOR, LAST_SYNCED, GENERATION, HERO] {
        property(before, key)?;
    }
    let items = table(before, "item")?;
    write
        .tracks
        .iter()
        .map(|track| {
            let item = track_with_sync_id(before, *track as i64)
                .with_context(|| format!("song {track:016x} is not on the phone"))?;
            ensure!(
                typed::int(items, items.one("item_pid", item)?, "media_type")? == MUSIC,
                "song {track:016x} is not music"
            );
            Ok(item)
        })
        .collect()
}

pub fn verify_playlist_write(
    before: &Tables,
    after: &Tables,
    write: &PlaylistWrite,
    base_anchor: u32,
    between_runs: Option<BetweenRuns<'_>>,
) -> Result<PlaylistWriteReceipt> {
    let items = qualify_playlist_write(before, write)?;
    let pid = write.playlist as i64;
    ensure!(
        before.keys().eq(after.keys())
            && before.iter().all(|(n, t)| {
                t.columns == after[n].columns && t.definitions == after[n].definitions
            }),
        "playlist write table set or column definitions differ"
    );
    ensure!(
        decimal(property(before, ANCHOR)?, false)? == i64::from(base_anchor),
        "playlist write before state is not at the prepared anchor"
    );
    let anchor = base_anchor
        .checked_add(1)
        .context("playlist write anchor exhausted")?;
    let base = decimal(property(before, LAST_SYNCED)?, false)?;
    let highest = decimal(property(after, LAST_SYNCED)?, false)?;
    let hero = decimal(property(after, HERO)?, false)?;
    ensure!(
        decimal(property(after, ANCHOR)?, false)? == i64::from(anchor) && highest > base,
        "playlist write anchor or last-synced property differs"
    );
    ensure!(
        hero == highest || hero == decimal(property(before, HERO)?, false)?,
        "playlist write hero revision progress differs"
    );

    let changed_columns = written(before, after, write, &items)?;
    let revision = own_revision(before, after, write, base, highest)?;

    // Everything else, without the written playlist's own rows on both sides.
    let mut expected = before.clone();
    let members_before = take_own(&mut expected, pid)?;
    let mut observed = after.clone();
    take_own(&mut observed, pid)?;
    let own_cover = take_cover(&mut expected, &mut observed, pid)?;
    let others = expected.clone();
    let new_sort_name = take_sort_name(&mut expected, after, &write.name)?;
    let mut keep_local_evaluations =
        playlists::evaluate_untouched(&others, &observed, &mut expected, &[])?;
    let rows = playlists::keep_local_rows(&observed, &[], &keep_local_evaluations)?;
    playlists::add_keep_local(
        &mut expected,
        &mut [],
        &mut keep_local_evaluations,
        rows,
        highest,
    )?;
    let recent_counter_resets =
        recent_counter_resets(before, after, &mut expected, &BTreeSet::new())?;
    let filled_phone_entries = fill_phone_entries(before, after, &mut expected)?;
    let covered_representatives = take_covered_moves(before, after, &mut expected)?;
    let property_changes = property_changes(before, after, &mut expected)?;
    let stray_rows = absorb_stray_rows(&mut expected, &observed, stray_window(between_runs))?;
    let between_runs_playback = match between_runs {
        Some(absorb) => absorb(&mut expected, &observed, highest)?,
        None => None,
    };
    let mismatches: Vec<_> = expected
        .iter()
        .filter(|(n, t)| t.rows != observed[*n].rows)
        .map(|(n, _)| n.as_str())
        .collect();
    ensure!(
        mismatches.is_empty(),
        "unmodelled playlist write rows in tables: {}{}",
        mismatches.join(", "),
        phone_entry_file_note(before, after)
    );
    Ok(PlaylistWriteReceipt {
        schema: "music-protocol.playlist-write-sql",
        playlist_pid: pid,
        new: write.new,
        members_before,
        members: items.len(),
        revision,
        own_cover,
        changed_columns,
        new_sort_name,
        keep_local_evaluations,
        property_changes,
        recent_counter_resets,
        filled_phone_entries,
        covered_representatives,
        stray_rows,
        between_runs_playback,
    })
}

/// The written playlist holds the name and exactly the members asked for, in
/// order. Returns the columns of its row an update changed.
fn written(
    before: &Tables,
    after: &Tables,
    write: &PlaylistWrite,
    items: &[i64],
) -> Result<Vec<String>> {
    let pid = write.playlist as i64;
    ensure!(
        playlists::ordinary(after)?.contains(&pid),
        "the phone holds no ordinary playlist {pid} after the session (with iCloud Music Library on, it ignores playlists from a computer)"
    );
    let containers = table(after, "container")?;
    let row = containers.one("container_pid", pid)?;
    ensure!(
        containers.at(row, "name")?.text()? == write.name,
        "playlist {pid} has another name than the one sent"
    );
    ensure!(
        typed::int(containers, row, "contained_media_type")? == MUSIC,
        "playlist {pid} is not a music playlist after the session"
    );
    let members = table(after, "container_item")?;
    let mut list = Vec::new();
    for (r, n) in &members.rows {
        if typed::int(members, r, "container_pid")? == pid {
            ensure!(*n == 1, "playlist {pid} holds a duplicate membership row");
            list.push((
                typed::int(members, r, "position")?,
                typed::int(members, r, "item_pid")?,
            ));
        }
    }
    list.sort_unstable();
    ensure!(
        list.iter()
            .enumerate()
            .all(|(index, (position, _))| *position == index as i64)
            && list.iter().map(|(_, item)| item).eq(items),
        "playlist {pid} doesn't hold the songs that were sent, in their order ({} on the phone, {} sent)",
        list.len(),
        items.len()
    );
    let counts = table(after, "container_item_media_type")?;
    let count = counts.one("container_pid", pid)?;
    ensure!(
        typed::int(counts, count, "media_type")? == MUSIC
            && typed::int(counts, count, "count")? == items.len() as i64,
        "playlist {pid} has another song count than the list sent"
    );
    let seeds = table(after, "container_seed")?;
    for seed in seeds.rows.keys() {
        ensure!(
            typed::int(seeds, seed, "container_pid")? != pid
                || typed::int(seeds, seed, "item_pid")? == 0
                    && typed::int(seeds, seed, "seed_order")? == 0,
            "playlist {pid} has an unmodelled seed row"
        );
    }
    if write.new {
        return Ok(Vec::new());
    }
    let old = table(before, "container")?.one("container_pid", pid)?;
    Ok(containers
        .columns
        .iter()
        .zip(old.iter().zip(row.iter()))
        .filter(|(_, (was, now))| was != now)
        .map(|(name, _)| name.to_string())
        .collect())
}

/// The playlist's live revision is one the session wrote.
fn own_revision(
    before: &Tables,
    after: &Tables,
    write: &PlaylistWrite,
    base: i64,
    highest: i64,
) -> Result<(Option<i64>, i64)> {
    let pid = write.playlist as i64;
    let old = match write.new {
        true => None,
        false => playlists::own_revisions(before, pid)?
            .get(&0)
            .map(|(_, n)| *n),
    };
    let (_, now) = playlists::own_revisions(after, pid)?
        .remove(&0)
        .with_context(|| format!("playlist {pid} has no live revision after the session"))?;
    ensure!(
        now > base && now <= highest,
        "playlist {pid} revision {now} was not written by the session"
    );
    Ok((old, now))
}

/// A playlist name new to the library adds its one `sort_map` row.
fn take_sort_name(expected: &mut Tables, after: &Tables, name: &str) -> Result<bool> {
    let name = Cell::Text(name.into());
    if !typed::absent(table(expected, "sort_map")?, "name", name.clone())? {
        return Ok(false);
    }
    let Ok(row) = typed::unique(table(after, "sort_map")?, "name", name) else {
        return Ok(false);
    };
    let row = row.clone();
    expected
        .get_mut("sort_map")
        .context("sort_map absent")?
        .rows
        .insert(row, 1);
    Ok(true)
}

/// Take the playlist's own rows and revisions out; returns its member count.
fn take_own(tables: &mut Tables, pid: i64) -> Result<usize> {
    let mut members = 0;
    for name in OWN {
        let t = tables.get_mut(name).context("container table absent")?;
        let key = t.column("container_pid")?;
        t.rows.retain(|r, n| {
            let own = r[key] == Cell::Integer(pid);
            if own && name == "container_item" {
                members += *n as usize;
            }
            !own
        });
    }
    let t = tables
        .get_mut("entity_revision")
        .context("revisions absent")?;
    let (entity, class) = (t.column("entity_pid")?, t.column("class")?);
    t.rows.retain(|r, _| {
        r[entity] != Cell::Integer(pid) || r[class] != Cell::Integer(playlists::CLASS)
    });
    Ok(members)
}

/// A playlist's `entity_type` in the cover tables.
const PLAYLIST_COVER: i64 = 1;

/// Take the playlist's own cover out on both sides: its registrations, and the
/// pictures nothing but it uses. True when it has one after the session. Any
/// other entity's cover stays in, and has to be as it was.
fn take_cover(expected: &mut Tables, observed: &mut Tables, pid: i64) -> Result<bool> {
    let mut tokens = BTreeSet::new();
    let mut after = false;
    for (tables, is_after) in [(&mut *expected, false), (&mut *observed, true)] {
        for name in ["artwork_token", "best_artwork_token"] {
            let Some(t) = tables.get_mut(name) else {
                continue;
            };
            let (entity, kind) = (t.column("entity_pid")?, t.column("entity_type")?);
            let token = match name {
                "artwork_token" => Some(t.column("artwork_token")?),
                _ => None,
            };
            t.rows.retain(|r, _| {
                let own =
                    r[entity] == Cell::Integer(pid) && r[kind] == Cell::Integer(PLAYLIST_COVER);
                if let (true, Some(token)) = (own, token) {
                    tokens.insert(r[token].clone());
                    after |= is_after;
                }
                !own
            });
        }
    }
    for tables in [&*expected, &*observed] {
        if let Some(t) = tables.get("artwork_token") {
            let token = t.column("artwork_token")?;
            for row in t.rows.keys() {
                tokens.remove(&row[token]);
            }
        }
    }
    for tables in [expected, observed] {
        if let Some(t) = tables.get_mut("artwork") {
            let token = t.column("artwork_token")?;
            t.rows.retain(|r, _| !tokens.contains(&r[token]));
        }
    }
    Ok(after)
}

/// The playlist's rows in its own tables, as they are.
fn own_rows(tables: &Tables, pid: i64) -> Result<Vec<(&'static str, Row)>> {
    let mut rows = Vec::new();
    for name in OWN {
        let t = table(tables, name)?;
        let key = t.column("container_pid")?;
        rows.extend(
            t.rows
                .keys()
                .filter(|r| r[key] == Cell::Integer(pid))
                .map(|r| (name, r.clone())),
        );
    }
    Ok(rows)
}

fn class_rows(tables: &Tables, pid: i64) -> Result<Vec<Row>> {
    let t = table(tables, "entity_revision")?;
    let (entity, class) = (t.column("entity_pid")?, t.column("class")?);
    Ok(t.rows
        .keys()
        .filter(|r| r[entity] == Cell::Integer(pid) && r[class] == Cell::Integer(playlists::CLASS))
        .cloned()
        .collect())
}

/// True when the anchor did not move and the playlist is as before (absent,
/// for a new one): the session demonstrably did not apply.
pub fn playlist_write_not_applied(
    before: &Tables,
    after: &Tables,
    write: &PlaylistWrite,
) -> Result<bool> {
    let pid = write.playlist as i64;
    Ok(property(before, ANCHOR)? == property(after, ANCHOR)?
        && own_rows(before, pid)? == own_rows(after, pid)?
        && class_rows(before, pid)? == class_rows(after, pid)?)
}

#[cfg(test)]
mod tests;
