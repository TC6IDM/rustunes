//! The `metadata cover` command: give one track on the phone another cover, in
//! one verified session that sends the picture and nothing of the song.
//!
//! `artwork` does that for an ALAC song this tool sent, from the song's own
//! file. This one takes any installed track and a picture, so a song in
//! another format gets a new cover too, and keeps its plays, which sending the
//! song again would lose. The session is journaled as a metadata batch
//! (`execution::metadata_batch`): its operation says what it writes.
use anyhow::{Context, Result, ensure};
use std::{path::Path, time::SystemTime};

use crate::engine::{
    execution::{
        metadata_batch::{self, Targets},
        native_artwork,
        native_insert::{Control, durable_write},
        removal_batch,
        replace::ensure_no_unfinished_attempt,
        run_journal::{Ask, RunJournal, Taken},
    },
    state::{held, journal::MetadataBatchState, layout},
};
use music_protocol::catalogue::artwork_update;
use music_protocol::media::artwork::Cover;

pub struct Options<'a> {
    pub track: u64,
    pub cover: &'a Cover,
    pub journal: Option<&'a Path>,
    pub state: &'a Path,
    pub host_name: &'a str,
    pub dry_run: bool,
    /// How this command reached the phone (`Engine::command_options`).
    pub connection: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Preview,
    Cancelled,
    /// On the phone and read back, under this number.
    Applied(u32),
}

pub(crate) async fn change(
    o: Options<'_>,
    control: &Control,
    confirm: impl FnOnce(&str) -> Result<bool>,
) -> Result<Outcome> {
    let directory = layout::new_run(o.state)?;
    let (identity, mut before) =
        removal_batch::capture_fresh(&directory.join("cover"), control).await?;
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
        control,
    )
    .await?;
    // Unfinished work stops a dry run too, naming the `resume` that settles it.
    if resolved.exists()? {
        ensure_no_unfinished_attempt(
            resolved.path(),
            &identity,
            o.state,
            &directory.join("cover").join("snapshot"),
            o.connection,
        )?;
    }
    let title = before
        .current
        .catalog
        .tracks()
        .iter()
        .find(|t| t.sync_id == o.track)
        .map(|t| t.metadata.title.clone())
        .with_context(|| format!("no song on the phone has the number {:016x}", o.track))?;
    if o.dry_run {
        return Ok(Outcome::Preview);
    }
    if !confirm(&title)? {
        return Ok(Outcome::Cancelled);
    }
    let mut journal = resolved.writable(&identity)?;
    let mut attempt = 1;
    let (settled, cache) = loop {
        let cache = native_artwork::allocate_cache_id(
            &before.current.catalog,
            before.current.artwork_db.bytes(),
            &journal,
        )?;
        let operation = artwork_update::prepare(
            &before.current.catalog,
            o.track,
            cache,
            o.cover,
            SystemTime::now(),
        )?;
        durable_write(&before.directory, "planned-operation.plist", &operation)?;
        let result = metadata_batch::submit(
            &mut journal,
            &identity,
            &before,
            &operation,
            Targets::TrackCover(o.track, o.cover),
            None,
            o.host_name,
            control,
        )
        .await;
        match result {
            // A song started or ended before the session began: nothing was
            // sent, and a cover depends on nothing that changed.
            Err(error)
                if attempt < removal_batch::DRIFT_ATTEMPTS
                    && held::is_drift(&error)
                    && control.check().is_ok()
                    && matches!(journal.outstanding_metadata_batch(), Ok(None)) =>
            {
                tracing::info!(
                    "The phone's library changed before the cover was sent ({error:#}); capturing it again"
                );
                attempt += 1;
                before = removal_batch::capture_before(
                    &directory.join(format!("cover-attempt-{attempt}")),
                    &identity,
                    control,
                )
                .await?;
            }
            result => {
                let settled =
                    result.with_context(|| format!("evidence: {}", directory.display()))?;
                break (settled, cache);
            }
        }
    };
    ensure!(
        settled.state == MetadataBatchState::Verified && settled.updated == 1,
        "the phone did not take the cover (batch {} is {}); it can be sent again; evidence: {}",
        settled.batch.as_i64(),
        settled.state.as_str(),
        settled.evidence.display()
    );
    Ok(Outcome::Applied(cache))
}
