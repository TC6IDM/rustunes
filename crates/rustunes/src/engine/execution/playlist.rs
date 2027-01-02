//! The `playlist` command: make an ordinary playlist, or change one a computer
//! put on the phone, in one verified metadata-only session.
//!
//! The phone knows no operation for a single member, so a change always sends
//! the complete list. It is worked out from the list the phone holds in the
//! very capture the session is checked against: a member that somebody else
//! added stays, and a song taken out of a playlist stays on the phone. An
//! empty list is never sent. The session is journaled as a metadata batch
//! (`execution::metadata_batch`): its operation says what it writes.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeSet,
    io::Read,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::engine::{
    execution::{
        metadata_batch::{self, Targets},
        native_artwork,
        native_insert::{Control, durable_write},
        removal_batch::{self, Before},
        replace::ensure_no_unfinished_attempt,
        run_journal::{Ask, RunJournal, Taken},
    },
    state::{held, journal::MetadataBatchState, layout, snapshot},
};
use music_protocol::catalogue::{
    playlist_edit::{self, PlaylistView, PlaylistWrite},
    removal::{PhonePlaylist, Tables, phone_playlists, qualify_playlist_write},
    sqlite::Catalog,
};
use music_protocol::media::artwork::Cover;

/// What is asked for. Songs are named by their number on the phone.
#[derive(Clone, Debug)]
pub enum Change {
    Create {
        name: String,
        tracks: Vec<u64>,
    },
    Update {
        /// The playlist's number, or its name when only one has it.
        playlist: String,
        rename: Option<String>,
        list: ListChange,
        /// A cover comes along, so it is written even when nothing else changes.
        cover: bool,
    },
}

#[derive(Clone, Debug)]
pub enum ListChange {
    Keep,
    /// Exactly these, in this order.
    Replace(Vec<u64>),
    /// The list on the phone without `remove`, then `add` at its end.
    Edit {
        add: Vec<u64>,
        remove: Vec<u64>,
    },
}

/// The planned change, for review before anything is sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The playlist as the phone holds it; None for a new one.
    pub before: Option<PhonePlaylist>,
    /// None when the phone holds all of it already.
    pub write: Option<PlaylistWrite>,
}

impl Plan {
    /// Songs the change puts in, and takes out of the playlist.
    pub fn difference(&self) -> (Vec<u64>, Vec<u64>) {
        let old = self.before.as_ref().map_or(&[][..], |p| &p.tracks);
        let Some(write) = &self.write else {
            return (Vec::new(), Vec::new());
        };
        let without = |from: &[u64], other: &[u64]| {
            let other: BTreeSet<_> = other.iter().collect();
            from.iter()
                .filter(|t| !other.contains(t))
                .copied()
                .collect()
        };
        (without(&write.tracks, old), without(old, &write.tracks))
    }
}

/// Plan `change` against one exact catalogue state. `number` is the one a new
/// playlist gets, and `now` whole seconds since 1970: the same arguments on an
/// unchanged playlist give the same plan.
pub(crate) fn plan(tables: &Tables, change: &Change, number: u64, now: u64) -> Result<Plan> {
    let playlists = phone_playlists(tables)?;
    let plan = match change {
        Change::Create { name, tracks } => {
            playlist_edit::validate_name(name)?;
            if let Some(same) = playlists.iter().find(|p| p.name == *name) {
                bail!(
                    "the phone already has a playlist named {name:?} ({:016x}); change that one with `playlist update`, or choose another name",
                    same.playlist
                );
            }
            Plan {
                before: None,
                write: Some(PlaylistWrite {
                    playlist: number,
                    new: true,
                    name: name.clone(),
                    created: now,
                    modified: now,
                    view: PlaylistView::NEW,
                    tracks: tracks.clone(),
                    cover: None,
                }),
            }
        }
        Change::Update {
            playlist,
            rename,
            list,
            cover,
        } => {
            let found = find(&playlists, playlist)?.clone();
            if let Some(reason) = found.fixed {
                bail!("playlist {:?} can't be changed: {reason}", found.name);
            }
            let tracks = match list {
                ListChange::Keep => found.tracks.clone(),
                ListChange::Replace(tracks) => tracks.clone(),
                ListChange::Edit { add, remove } => {
                    let mut tracks = found.tracks.clone();
                    tracks.retain(|t| !remove.contains(t));
                    for track in add {
                        if !tracks.contains(track) {
                            tracks.push(*track);
                        }
                    }
                    tracks
                }
            };
            let name = rename.clone().unwrap_or_else(|| found.name.clone());
            let changed = *cover || name != found.name || tracks != found.tracks;
            let write = changed.then_some(PlaylistWrite {
                playlist: found.playlist,
                new: false,
                name,
                created: found.created,
                modified: now,
                view: found.view,
                tracks,
                cover: None,
            });
            if let Some(write) = &write {
                // A song without a number can't be sent back, and leaving it
                // out would take it from the playlist.
                let nameless = write.tracks.iter().filter(|t| **t == 0).count();
                ensure!(
                    nameless == 0,
                    "playlist {:?} holds {nameless} song(s) that no computer put on the phone, so its list can't be sent without losing them",
                    found.name
                );
                ensure!(
                    !write.tracks.is_empty(),
                    "playlist {:?} would be left without songs; nothing was sent",
                    found.name
                );
            }
            Plan {
                before: Some(found),
                write,
            }
        }
    };
    if let Some(write) = &plan.write {
        qualify_playlist_write(tables, write)?;
    }
    Ok(plan)
}

/// A playlist by its number, or by a name that only one has.
fn find<'a>(playlists: &'a [PhonePlaylist], wanted: &str) -> Result<&'a PhonePlaylist> {
    if wanted.len() == 16
        && let Ok(number) = u64::from_str_radix(wanted, 16)
        && let Some(found) = playlists.iter().find(|p| p.playlist == number)
    {
        return Ok(found);
    }
    let named: Vec<_> = playlists.iter().filter(|p| p.name == wanted).collect();
    match named.as_slice() {
        [] => bail!("the phone has no playlist {wanted:?}; `playlist list` shows them"),
        [found] => Ok(found),
        several => bail!(
            "{} playlists on the phone are named {wanted:?}; give the number of one: {}",
            several.len(),
            several
                .iter()
                .map(|p| format!("{:016x} ({} songs)", p.playlist, p.tracks.len()))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The `playlist list` request: from a saved snapshot, or the phone as it is.
/// With the catalogue they came from, so the songs need no second capture.
pub(crate) async fn list(
    saved: Option<&Path>,
    state: &Path,
    control: &Control,
) -> Result<(Catalog, Vec<PhonePlaylist>)> {
    let directory = layout::new_run(state)?;
    if let Some(path) = saved {
        let saved = snapshot::open(path)?;
        let sql = removal_batch::materialize(&saved, &directory.join("sql"), control)?;
        let found = phone_playlists(&sql.tables)?;
        return Ok((saved.catalog, found));
    }
    let (_, before) = removal_batch::capture_fresh(&directory.join("playlists"), control).await?;
    let found = phone_playlists(&before.sql.tables)?;
    Ok((before.current.catalog, found))
}

pub struct Options<'a> {
    pub change: Change,
    /// The picture the playlist gets. Its number is given just before sending.
    pub cover: Option<&'a Cover>,
    /// Plan against this saved snapshot instead of the phone; dry runs only.
    pub snapshot: Option<&'a Path>,
    pub journal: Option<&'a Path>,
    pub state: &'a Path,
    pub host_name: &'a str,
    pub dry_run: bool,
    /// How this command reached the phone (`Engine::command_options`).
    pub connection: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The phone holds the playlist exactly so already.
    Unchanged,
    Preview,
    Cancelled,
    /// Written, read back and compared.
    Applied {
        playlist: u64,
        songs: usize,
        /// The number the cover was sent under, as `playlist list` has it.
        cover: Option<u32>,
    },
}

/// Plan the change against a fresh capture (or a saved snapshot, for a dry
/// run), show it, ask, and send it. The capture that plans the change is the
/// session's before-state.
pub(crate) async fn change(
    o: Options<'_>,
    control: impl Fn() -> Control,
    show: impl FnOnce(&Plan) -> Result<()>,
    confirm: impl FnOnce(&Plan) -> Result<bool>,
) -> Result<Outcome> {
    let directory = layout::new_run(o.state)?;
    let number = fresh_number()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    if let Some(path) = o.snapshot {
        ensure!(o.dry_run, "a saved snapshot can only plan a dry run");
        let saved = snapshot::open(path)?;
        let sql = removal_batch::materialize(&saved, &directory.join("sql"), &control())?;
        let planned = plan(&sql.tables, &o.change, number, now)?;
        save_operation(&planned, &saved.catalog, &directory)?;
        show(&planned)?;
        return Ok(match planned.write {
            None => Outcome::Unchanged,
            Some(_) => Outcome::Preview,
        });
    }
    let control = control();
    let (identity, mut before) =
        removal_batch::capture_fresh(&directory.join("playlist"), &control).await?;
    let resolved = RunJournal::resolve(
        Ask {
            state: o.state,
            run: &directory,
            explicit: o.journal,
            dry_run: o.dry_run,
            library: None,
            recursive: false,
        },
        &before.snapshot,
        Taken::ByThisRun,
        &control,
    )
    .await?;
    // Unfinished work stops a dry run too, naming the `resume` that settles it.
    if resolved.exists()? {
        ensure_no_unfinished_attempt(
            resolved.path(),
            &identity,
            o.state,
            &directory.join("playlist").join("snapshot"),
            o.connection,
        )?;
    }
    let planned = plan(&before.sql.tables, &o.change, number, now)?;
    save_operation(&planned, &before.current.catalog, &directory)?;
    show(&planned)?;
    let Some(write) = &planned.write else {
        return Ok(Outcome::Unchanged);
    };
    if o.dry_run {
        return Ok(Outcome::Preview);
    }
    if !confirm(&planned)? {
        return Ok(Outcome::Cancelled);
    }
    let mut journal = resolved.writable(&identity)?;
    let mut attempt = 1;
    let (settled, cover) = loop {
        let mut write = write.clone();
        if o.cover.is_some() {
            write.cover = Some(native_artwork::allocate_cache_id(
                &before.current.catalog,
                before.current.artwork_db.bytes(),
                &journal,
            )?);
        }
        let operation = operation(&write, &before)?;
        let result = metadata_batch::submit(
            &mut journal,
            &identity,
            &before,
            &operation,
            Targets::Playlist(write.playlist, o.cover),
            None,
            o.host_name,
            &control,
        )
        .await;
        match result {
            // A song started or ended before the session began: nothing was
            // sent, so the change is planned again from a fresh capture. It
            // goes only when that gives exactly the plan that was shown.
            Err(error)
                if attempt < removal_batch::DRIFT_ATTEMPTS
                    && held::is_drift(&error)
                    && control.check().is_ok()
                    && matches!(journal.outstanding_metadata_batch(), Ok(None)) =>
            {
                tracing::info!(
                    "The phone's library changed before the playlist was sent ({error:#}); capturing it again"
                );
                attempt += 1;
                let (again, fresh) = removal_batch::capture_fresh(
                    &directory.join(format!("playlist-attempt-{attempt}")),
                    &control,
                )
                .await?;
                ensure!(
                    again.device_digest() == identity.device_digest()
                        && again.library_digest() == identity.library_digest(),
                    "the connected phone or library changed; nothing was sent"
                );
                ensure!(
                    plan(&fresh.sql.tables, &o.change, number, now)? == planned,
                    "the playlist changed on the phone after the change was shown; nothing was sent"
                );
                before = fresh;
            }
            result => {
                let settled =
                    result.with_context(|| format!("evidence: {}", directory.display()))?;
                break (settled, write.cover);
            }
        }
    };
    ensure!(
        settled.state == MetadataBatchState::Verified,
        "the phone did not apply the playlist (batch {} is {}); evidence: {}",
        settled.batch.as_i64(),
        settled.state.as_str(),
        settled.evidence.display()
    );
    Ok(Outcome::Applied {
        playlist: write.playlist,
        songs: write.tracks.len(),
        cover,
    })
}

fn operation(write: &PlaylistWrite, before: &Before) -> Result<Vec<u8>> {
    playlist_edit::encode(&before.current.catalog, write, SystemTime::now())
}

/// Keep what would be sent with the run.
fn save_operation(plan: &Plan, catalog: &Catalog, directory: &Path) -> Result<()> {
    if let Some(write) = &plan.write {
        durable_write(
            directory,
            "planned-operation.plist",
            &playlist_edit::encode(catalog, write, SystemTime::now())?,
        )?;
    }
    Ok(())
}

/// A new playlist's number: random, positive and nonzero, like Apple's.
fn fresh_number() -> Result<u64> {
    let mut bytes = [0; 8];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok((u64::from_le_bytes(bytes) & i64::MAX as u64).max(1))
}

#[cfg(test)]
mod tests;
