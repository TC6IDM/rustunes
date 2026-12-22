//! Updates the phone's group rules let no sequence of edits finish: the
//! planner runs the session schedule on its snapshot and leaves each such
//! Update out of the run as a Skip.

use std::collections::BTreeMap;

use anyhow::{Context, Result};

use super::{Decision, Plan, SkipCause, artwork_recent_reset_disclosure, skip, update};

/// The first id the scheduling dry run gives a group it creates. These ids
/// are never sent; counting from a fixed start makes a plan built again from
/// the same snapshot leave out the same tracks.
const SCHEDULE_ID_BASE: u64 = 0x5ced_0000_0000_0000;

/// Leave out each Update the phone's group rules let no sequence of edits
/// finish: an artist, album or album artist an edit may change only through
/// the group's stored representative (docs/05-receiver-operations.md,
/// section 2). It becomes a Skip that `sync --replace-changed` replaces, and
/// the rest of the run goes on without it. Ids are drawn from a counter, so a
/// plan built again from the same snapshot leaves out the same tracks.
pub(super) fn leave_out(
    plan: &mut Plan,
    snapshot: &crate::engine::state::snapshot::Snapshot,
    control: Option<&crate::engine::execution::native_insert::Control>,
) -> Result<()> {
    use crate::engine::{execution::metadata_batch::MAX_SESSIONS, planning::metadata_edit as edit};
    let catalog = &snapshot.catalog;
    let mut requests = Vec::new();
    for row in &plan.sources {
        let Decision::Update { track_id, changes } = &row.decision else {
            continue;
        };
        if !changes
            .iter()
            .any(|c| matches!(c.field, "artist" | "album" | "album_artist"))
        {
            continue;
        }
        let track = u64::from_str_radix(track_id, 16)?;
        let (Some(desired), Some(current)) = (
            row.projected.as_ref(),
            catalog.tracks().iter().find(|t| t.sync_id == track),
        ) else {
            continue;
        };
        if let Some(request) = update::request(desired, catalog, current)? {
            requests.push(request);
        }
    }
    if requests.is_empty() {
        return Ok(());
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "rustunes-update-schedule-{}-{nanos}",
        std::process::id()
    ));
    let mut budget = match control {
        Some(control) => {
            crate::engine::verification::sql_tables::reader::Budget::new_cancellable_until(
                control.deadline.into_std(),
                std::sync::Arc::clone(&control.cancelled),
            )
        }
        None => crate::engine::verification::sql_tables::reader::Budget::new(),
    };
    let materialized = crate::engine::verification::sql_tables::reader::materialize(
        crate::engine::verification::sql_tables::Capture::bound(
            &snapshot.catalog_database,
            snapshot.catalog_wal.as_deref(),
            catalog.source_hashes(),
        )?,
        &directory,
        &mut budget,
    );
    let removed = std::fs::remove_dir_all(&directory);
    let tables = materialized?.tables;
    if let Err(error) = removed
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error).context("removing the scheduling copy of the catalogue");
    }
    let cat = edit::Catalogue::read(&tables)?;
    for request in &mut requests {
        cat.respell(request)?;
    }
    let mut next = SCHEDULE_ID_BASE;
    let mut fresh = move || {
        next += 1;
        next
    };
    let edit::ScheduleOutcome::Scheduled { excluded, .. } =
        edit::schedule_excluding(&tables, &requests, MAX_SESSIONS, &mut fresh)?
    else {
        return Ok(());
    };
    if excluded.is_empty() {
        return Ok(());
    }
    let excluded: BTreeMap<String, String> = excluded
        .into_iter()
        .map(|(track, reason)| (format!("{track:016x}"), reason))
        .collect();
    let code = "metadata_update_needs_replacement";
    for index in 0..plan.sources.len() {
        let Decision::Update { track_id, .. } = &plan.sources[index].decision else {
            continue;
        };
        let Some(why) = excluded.get(&track_id.to_ascii_lowercase()) else {
            continue;
        };
        plan.sources[index].decision = Decision::Skip {
            code,
            reason: skip::group_rules_reason(),
            message: format!("{GROUP_RULES}: {why}"),
            cause: SkipCause::GroupRules,
        };
    }
    // A cover these rows would have sent no longer goes.
    let (plays, skips) = artwork_recent_reset_disclosure(&plan.sources, catalog);
    plan.artwork_import_recent_play_resets = plays;
    plan.artwork_import_recent_skip_resets = skips;
    Ok(())
}

/// How an Update the group rules leave waiting is described.
const GROUP_RULES: &str =
    "the phone files songs under shared artist and album rows, and no edit can move this one";
