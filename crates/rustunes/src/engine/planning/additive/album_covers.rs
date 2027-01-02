//! Covers sent again for albums that show none: an album an edit session
//! moved tracks into starts without a cover until one of its members' covers
//! is sent again.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use music_protocol::catalogue::sqlite::Catalog;

use super::{ArtworkDecision, Decision, SourceDecision, pid};

/// Whether `row`'s cover can go to its album again: an owned ALAC,
/// its one phone match, whose cover the journal verified and the phone still
/// registers (`assign`).
pub(crate) fn album_cover_candidate(row: &SourceDecision) -> bool {
    matches!(row.artwork, ArtworkDecision::VerifiedJournalMatch { .. })
        && row.mp3.is_none()
        && matches!(&row.matches[..], [only] if only.ownership == "inserted_by_us")
}

/// For each album with live tracks that shows no cover, the first member by
/// disc and track number among the kept owned ALAC tracks whose
/// verified cover the phone still registers: its cover is sent again, and
/// the album takes it. Albums with no such member stay as they are.
pub(super) fn assign(rows: &mut [SourceDecision], catalog: &Catalog) -> Result<()> {
    let artwork = catalog.artwork();
    let covered: BTreeSet<u64> = artwork
        .album_cache_ids()
        .iter()
        .filter(|(_, id)| artwork.cached_ids().contains(id))
        .map(|(album, _)| *album)
        .collect();
    let tracks: BTreeMap<u64, &music_protocol::catalogue::sqlite::Track> =
        catalog.tracks().iter().map(|t| (t.sync_id, t)).collect();
    let mut chosen: BTreeMap<u64, ((u32, u32, u64), usize)> = BTreeMap::new();
    for (index, row) in rows.iter().enumerate() {
        if !matches!(row.decision, Decision::Keep) || !album_cover_candidate(row) {
            continue;
        }
        let [only] = &row.matches[..] else {
            continue;
        };
        let id = u64::from_str_radix(&only.track_id, 16)
            .with_context(|| format!("track id {:?}", only.track_id))?;
        let Some(track) = tracks.get(&id) else {
            continue;
        };
        // An album whose sync id another album holds too cannot be named.
        if covered.contains(&track.album_sync_id)
            || catalog
                .shared_album_sync_ids()
                .contains(&track.album_sync_id)
        {
            continue;
        }
        let key = (
            track.metadata.disc_number,
            track.metadata.track_number,
            track.sync_id,
        );
        chosen
            .entry(track.album_sync_id)
            .and_modify(|best| {
                if key < best.0 {
                    *best = (key, index);
                }
            })
            .or_insert((key, index));
    }
    for (album, (_, index)) in chosen {
        let row = &mut rows[index];
        if let ArtworkDecision::VerifiedJournalMatch {
            sha256,
            bytes,
            cache_id,
        } = &row.artwork
        {
            row.artwork = ArtworkDecision::AlbumCoverMissing {
                sha256: sha256.clone(),
                bytes: *bytes,
                cache_id: *cache_id,
                album_id: pid(album),
            };
        }
    }
    Ok(())
}
