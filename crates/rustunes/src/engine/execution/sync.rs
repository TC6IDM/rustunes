//! End-to-end additive synchronization using the same saved-plan/apply boundary.
use std::{
    fs::File,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};

use crate::{
    engine::execution::apply,
    engine::execution::cover,
    engine::execution::run_journal::{Ask, Captured, RunJournal},
    engine::planning::additive::{ArtworkDecision, Decision},
    engine::planning::saved_plan,
    engine::planning::source_collection::SelectionOptions,
    engine::planning::source_collection::mp3::preparation::PreparedSource,
    engine::state::audio_index::Absent,
    engine::state::journal::{CoordinationId, Identity, Journal},
    engine::state::layout,
    engine::state::snapshot,
    engine::{
        Engine, Event, Hold, PlanRequest, SkipStage, Skipped, SyncHolds, SyncOutcome, SyncResult,
        execution::{insert_batch, metadata_batch, settle},
        planning::change::MAX_BATCH,
    },
};
use music_protocol::protocol::trace::private_write;

#[derive(Clone, Copy)]
pub struct Options<'a> {
    pub source: &'a Path,
    pub state: &'a Path,
    pub snapshot: Option<&'a Path>,
    pub journal: Option<&'a Path>,
    pub selection: &'a SelectionOptions,
    pub host_name: &'a str,
    pub dry_run: bool,
    pub seconds: u64,
    pub add_only: bool,
    /// Under `add_only`, send each new song's cover even when its album on
    /// the phone shows another image; the album then takes it (`push
    /// --song-covers`).
    pub song_covers: bool,
    /// Operations per native session: each new track and each removed track
    /// is one. At 1 each track has a session of its own, and an MP3 only a
    /// batch can send goes in an insert batch of its own.
    pub batch_size: usize,
    pub plan_options: &'a crate::engine::planning::PlanOptions,
    /// A saved plan's additions and updates (`apply`): this run's plan must
    /// name exactly these before anything is sent. The fresh syncs a run
    /// continues with are not pinned.
    pub pinned: Option<&'a crate::engine::ChangePins>,
    /// The library directory phone tracks are matched to when the journal
    /// must be carried forward first (`pull`); `None` carries only the
    /// earlier journal's bindings.
    pub library: Option<&'a Path>,
    /// Tracks the removal before this sync left it, fewer than a batch
    /// (`DeletionOutcome::Completed::left`): the first insert batch removes
    /// them in its session, before its new tracks, as Apple's host sends a
    /// sync. Without an insert batch they go in removal batches of their own,
    /// first; when the plan matches one, they go first and the sync plans
    /// again without them.
    pub removals: &'a [u64],
    /// `sync`'s offer to remove the song files on the phone no song uses,
    /// made once, after earlier work is settled and before anything is sent
    /// (`leftover_files`). None for `push`, a replacement and a saved plan.
    pub leftover_files: Option<&'a crate::engine::LeftoverOffer<'a>>,
}

/// How many times a sync plans again on its own after an insert batch was
/// cut short and undone, as when the phone stops answering mid-upload.
const CONTINUATIONS: usize = 3;

/// How many fresh passes a sync makes, at most, to send covers to the albums
/// its edits moved tracks into (`send_album_covers`).
const COVER_PASSES: usize = 2;

/// Which pass of a sync `run_pass` makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pass {
    /// The sync, or a fresh pass that continues it.
    Sync,
    /// A fresh pass after the run's edits, for the album covers they left
    /// missing (`send_album_covers`).
    Covers,
}

pub(crate) async fn run(options: Options<'_>, engine: &Engine) -> Result<SyncResult> {
    let mut result = Box::pin(run_pass(options, None, engine, Pass::Sync)).await;
    // Work an earlier run left unfinished was settled first: the sync plans
    // again from a fresh capture, since its plan described the phone before.
    if result.as_ref().err().is_some_and(settled_first) {
        result = Box::pin(run_pass(
            Options {
                snapshot: None,
                ..options
            },
            None,
            engine,
            Pass::Sync,
        ))
        .await;
    }
    let mut removed = 0;
    if let Some(first) = result.as_ref().err().and_then(removed_first) {
        removed += first.0;
        result = Box::pin(run_pass(
            Options {
                snapshot: None,
                removals: &[],
                ..options
            },
            None,
            engine,
            Pass::Sync,
        ))
        .await;
    }
    // A continuation finds the removals done: they went with the first batch.
    let options = Options {
        removals: &[],
        ..options
    };
    for _ in 0..CONTINUATIONS {
        let Some(cut) = result.as_ref().err().and_then(cut_short) else {
            break;
        };
        removed += cut.1;
        engine.emit(Event::SyncResuming(&cut.0))?;
        result = Box::pin(run_pass(
            Options {
                snapshot: None,
                pinned: None,
                ..options
            },
            None,
            engine,
            Pass::Sync,
        ))
        .await;
    }
    let mut result = result?;
    result.removed += removed;
    if covers_due(&result, &options) {
        let quiet = engine.without_reports();
        let covers = Options {
            snapshot: None,
            pinned: None,
            leftover_files: None,
            ..options
        };
        Box::pin(send_album_covers(
            &mut result,
            options.pinned.is_some(),
            engine,
            || {
                Box::pin(async {
                    let done = run_pass(covers, None, &quiet, Pass::Covers).await?;
                    if done.outcome == SyncOutcome::Completed {
                        write_completion(&done)?;
                    }
                    Ok(done)
                })
            },
        ))
        .await?;
    }
    finish(&result, engine)?;
    Ok(result)
}

/// The run's one `complete.json` (when it completed) and `SyncFinished` (for a
/// sync that sent or a dry run; a held sync said so when it was held).
fn finish(result: &SyncResult, engine: &Engine) -> Result<()> {
    if result.outcome == SyncOutcome::Blocked {
        return Ok(());
    }
    if result.outcome == SyncOutcome::Completed {
        write_completion(result)?;
    }
    engine.emit(Event::SyncFinished(result))
}

/// Write `complete.json` in `result.run` from the finalized `SyncResult`, so
/// it matches the final `sync` report (after absorbing continuation and cover
/// passes).
fn write_completion(result: &SyncResult) -> Result<()> {
    let mut completion = serde_json::json!({
        "schema": "rustunes.sync-completion",
        "managed_covers_verified": result.managed_covers_verified,
        "existing_unmanaged_covers_unverified": result.existing_unmanaged_covers_unverified,
        "journal": result.journal,
        "plan": result.plan,
    });
    if result.metadata_updates_verified > 0 {
        completion["verified_metadata_updates"] = result.metadata_updates_verified.into();
    }
    if result.covers_left_out > 0 {
        completion["add_only_covers_left_out"] = result.covers_left_out.into();
    }
    if result.album_covers_waiting {
        completion["album_covers_waiting"] = true.into();
    }
    completion["skipped"] = serde_json::to_value(&result.skipped)?;
    private_write(
        &result.run.join("complete.json"),
        &serde_json::to_vec_pretty(&completion)?,
    )?;
    File::open(&result.run)?.sync_all()?;
    Ok(())
}

/// Whether the sync's edits left albums to send covers to: it sent, and
/// moved a track whose cover can go to its album again into another album.
/// A dry run sends nothing, and an add-only sync edits nothing.
fn covers_due(result: &SyncResult, options: &Options<'_>) -> bool {
    result.outcome == SyncOutcome::Completed
        && result.regrouped_albums
        && !options.dry_run
        && !options.add_only
}

/// Edits that move tracks into other albums leave albums the phone shows no
/// cover for until a cover of one of their members is sent again. A fresh
/// pass (`pass`) plans one for each (`ArtworkDecision::AlbumCoverMissing`)
/// and sends it, and so do further passes while a pass's own edits move more
/// tracks, up to `COVER_PASSES`. Each pass's work joins `result`.
///
/// These covers never fail a sync that has sent: a pass that fails or is
/// held, or albums still waiting after the last pass, leave a notice that the
/// next sync sends them, and the run ends with its outcome, as not having
/// sent everything. A saved plan's run (`pinned`) sends only what its plan
/// lists, so it only says so.
async fn send_album_covers<F, P>(
    result: &mut SyncResult,
    pinned: bool,
    engine: &Engine,
    mut pass: F,
) -> Result<()>
where
    F: FnMut() -> P,
    P: std::future::Future<Output = Result<SyncResult>>,
{
    let waiting = |result: &mut SyncResult, why: Option<&str>| {
        result.album_covers_waiting = true;
        engine.emit(Event::AlbumCoversWaiting(why))
    };
    if pinned {
        return waiting(result, None);
    }
    let mut regrouped = true;
    let mut passes = 0;
    while another_cover_pass(regrouped, passes) {
        passes += 1;
        engine.emit(Event::AlbumCoversFollowing)?;
        match pass().await {
            Ok(done) if done.outcome == SyncOutcome::Completed => {
                regrouped = done.regrouped_albums;
                result.absorb(done);
            }
            Ok(held) => {
                let why = format!("a fresh plan was held; its plan is {}", held.plan.display());
                result.absorb(held);
                return waiting(result, Some(&why));
            }
            Err(error) if engine.check().is_ok() => {
                return waiting(result, Some(&format!("{error:#}")));
            }
            Err(error) => return Err(error),
        }
    }
    if regrouped {
        return waiting(
            result,
            Some("the album covers took more passes than a sync makes"),
        );
    }
    Ok(())
}

/// Whether `send_album_covers` makes another pass: the last one's edits
/// moved tracks into other albums, and fewer than `COVER_PASSES` ran.
fn another_cover_pass(regrouped: bool, passes: usize) -> bool {
    regrouped && passes < COVER_PASSES
}

/// What a pass's plan asks of it, before anything is sent.
struct Planned {
    /// The sources the plan leaves out.
    skipped: Vec<Skipped>,
    /// What holds the sync, when the plan is not ready.
    held: Option<Vec<Hold>>,
    /// The metadata updates it sends.
    updates: Vec<metadata_batch::SourceUpdate>,
    /// A removal left to the sync goes first, and the sync plans again.
    remove_first: bool,
    /// Its updates move tracks into other albums (`regroups_albums`).
    regroups: bool,
}

/// Whether the plan's metadata updates move a track whose cover can go to
/// its album again into another album: a new album, album artist or
/// compilation flag for an owned ALAC whose cover is already verified
/// (`additive::album_cover_candidate`) or sent in this run's cover phase
/// (`SourceDecision::cover_resent`). Other formats' covers are not sent
/// again, so their albums take no pass.
fn regroups_albums(plan: &crate::engine::planning::additive::Plan, add_only: bool) -> bool {
    plan.sources.iter().any(|row| {
        (crate::engine::planning::additive::album_cover_candidate(row)
            || row.cover_resent(add_only).is_some())
            && matches!(&row.decision, Decision::Update { changes, .. }
                if changes.iter().any(|c| matches!(c.field, "album" | "album_artist" | "compilation")))
    })
}

/// Why an insert batch was cut short and undone, if that stopped the sync.
fn cut_short(error: &anyhow::Error) -> Option<&insert_batch::CutShort> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<insert_batch::CutShort>())
}

/// The removals left to the sync went first, alone (this many tracks),
/// because the plan matched one of their tracks or no insert batch takes
/// them; the sync plans again without them.
#[derive(Debug)]
struct RemovedFirst(usize);
impl std::fmt::Display for RemovedFirst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the {} removals left to this sync went first, alone",
            self.0
        )
    }
}
impl std::error::Error for RemovedFirst {}

/// Work an earlier run left unfinished was settled before this sync planned
/// (`settle::Earlier::settle`); the sync plans again from a fresh capture.
#[derive(Debug)]
struct SettledFirst;
impl std::fmt::Display for SettledFirst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "work an earlier run left unfinished was settled first; run this command again"
        )
    }
}
impl std::error::Error for SettledFirst {}

fn settled_first(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.downcast_ref::<SettledFirst>().is_some())
}

fn removed_first(error: &anyhow::Error) -> Option<&RemovedFirst> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<RemovedFirst>())
}

/// The same sync, with its insert batches linked as steps of an Active
/// `coordination` (a replacement); the caller holds its permit.
pub(crate) async fn run_with(
    options: Options<'_>,
    coordination: Option<CoordinationId>,
    engine: &Engine,
) -> Result<SyncResult> {
    let result = Box::pin(run_pass(options, coordination, engine, Pass::Sync)).await?;
    finish(&result, engine)?;
    Ok(result)
}

/// One pass of a sync: it plans from a capture and sends, but leaves its
/// `SyncFinished` to the caller, which may take further passes into its
/// result. A held pass reports what holds it.
async fn run_pass(
    options: Options<'_>,
    coordination: Option<CoordinationId>,
    engine: &Engine,
    pass: Pass,
) -> Result<SyncResult> {
    engine.check()?;
    ensure!(
        (1..=1800).contains(&options.seconds),
        "capture deadline must be 1..1800 seconds"
    );
    ensure!(
        (1..=MAX_BATCH).contains(&options.batch_size),
        "batch size must be 1..{MAX_BATCH}"
    );
    ensure!(
        (!options.dry_run && coordination.is_none()) || options.removals.is_empty(),
        "only a sync that sends removes the tracks a removal left it"
    );
    // A replacement carried its journal forward before it began, and names it.
    ensure!(
        coordination.is_none() || options.journal.is_some(),
        "a replacement's sync is given the replacement's journal"
    );
    // Invalid local selection and artist settings must fail before expensive device work.
    engine.artist_settings()?;
    crate::engine::planning::source_collection::select(options.source, options.selection)?;
    let run = layout::new_run(options.state)?;
    engine.emit(Event::RunEvidence(&run))?;
    // An interrupted insertion leaves rows without audio; once the journal is
    // known they must be its targets, which settling removes. A replacement's
    // sync begins on a journal its coordination settled.
    let absent = match coordination {
        None => Absent {
            any_unfilled: true,
            ..Absent::NONE
        },
        Some(_) => Absent::NONE,
    };
    let captured = match options.snapshot {
        Some(path) => Captured::saved(path, absent)?,
        None => {
            engine.emit(Event::ReadingDeviceSnapshot)?;
            Captured::take(
                run.join("snapshot"),
                absent,
                &engine.control(options.seconds),
            )
            .await?
        }
    };
    let resolved = RunJournal::resolve(
        Ask {
            state: options.state,
            run: &run,
            explicit: options.journal,
            dry_run: options.dry_run,
            library: options.library,
            recursive: options.selection.recursive,
        },
        &captured.snapshot,
        captured.taken,
        &engine.control(options.seconds),
    )
    .await?;
    let Captured {
        path: snapshot_path,
        snapshot: saved,
        identity,
        ..
    } = captured;
    let journal = resolved.path().to_path_buf();
    if coordination.is_none() {
        // Work an earlier run left unfinished is settled first, as resume
        // would, and the sync plans again from a fresh capture (`run`). A dry
        // run changes nothing, so it names what settles it.
        let earlier = settle::Earlier {
            journal: &journal,
            identity: &identity,
            state: options.state,
            snapshot: &snapshot_path,
        };
        earlier.only_unfinished(saved.index.unfilled())?;
        if options.dry_run {
            earlier.refuse(&engine.command_options())?;
        } else if earlier
            .settle(
                &run.join("settle"),
                options.host_name,
                engine,
                options.seconds,
            )
            .await?
            .is_some()
        {
            return Err(SettledFirst.into());
        }
        ensure!(
            saved.index.unfilled().is_empty(),
            "the phone holds tracks without audio that no unfinished insertion explains; nothing was sent"
        );
        // Nothing an earlier run began is unfinished now: a real run settled
        // it above, and a dry run refused it.
        if let Some(offer) = options.leftover_files {
            Box::pin(crate::engine::execution::leftover_files::offer(
                offer,
                &saved,
                &journal,
                &run,
                options.dry_run,
                engine,
                options.seconds,
            ))
            .await?;
        }
    }
    let plan = run.join("plan.json");
    let selection = options.selection.clone();
    let source = options.source.to_path_buf();
    let saved_path = snapshot_path.clone();
    let plan_path = plan.clone();
    let journal_option = journal.try_exists()?.then(|| journal.clone());
    let add_only = options.add_only;
    let plan_options = options.plan_options.clone();
    let pinned = options.pinned.cloned();
    let left: Vec<String> = options
        .removals
        .iter()
        .map(|t| format!("{t:016x}"))
        .collect();
    let left_ids: std::collections::BTreeSet<u64> = options.removals.iter().copied().collect();
    let empty_ids = std::collections::BTreeSet::new();
    let changes_albums = |ids: &std::collections::BTreeSet<u64>| {
        !ids.is_empty()
            && crate::engine::planning::source_collection::existing_phone_albums(
                &saved.catalog,
                &empty_ids,
            ) != crate::engine::planning::source_collection::existing_phone_albums(
                &saved.catalog,
                ids,
            )
    };
    let removals_change_albums = add_only && changes_albums(&left_ids);
    // In a dry run of `--add-remove`, `delete::run` did not remove
    // `pinned.removals` from the phone; credit additions against the
    // post-removal albums so preflight checks the same album state the real
    // run will see.
    let dry_run_engine;
    let engine = if options.dry_run
        && add_only
        && engine.assigned_credits().is_none()
        && let Some(pinned) = options.pinned
        && changes_albums(&pinned.removals)
    {
        let artists = engine.artist_settings()?;
        let selection =
            crate::engine::planning::source_collection::select(options.source, options.selection)?;
        let mut sources = crate::engine::planning::source_collection::inspect_with_progress(
            &selection,
            |_, _| engine.check(),
        )?;
        sources.assign_credits_excluding(&artists, Some(&saved.catalog), &pinned.removals);
        dry_run_engine = engine.with_assigned_credits(sources.assigned_credits());
        &dry_run_engine
    } else {
        engine
    };
    let planning_engine = engine.clone();
    let ready = tokio::task::spawn_blocking(move || {
        let report = planning_engine.plan(PlanRequest {
            source: &source,
            snapshot: &saved_path,
            journal: journal_option.as_deref(),
            output: Some(&plan_path),
            selection: &selection,
            add_only,
            plan_options: &plan_options,
        })?;
        planning_engine.emit(Event::PlanReady(&report))?;
        let mut planned = Planned {
            skipped: Skipped::planned(&report.plan),
            held: None,
            updates: Vec::new(),
            remove_first: false,
            regroups: false,
        };
        // The plan was made with the removals' tracks on the phone; one it
        // matches, or one whose removal changes the phone's existing albums
        // for add-only crediting, must go first, and the sync plan again
        // without it.
        let preserved = &report.plan.preserved_unmatched_device_tracks;
        if left.iter().any(|track| !preserved.contains(track)) || removals_change_albums {
            planned.remove_first = true;
            return Ok::<_, anyhow::Error>(planned);
        }
        if let Some(pinned) = &pinned {
            pinned.check_sync(&report.plan)?;
        }
        if report.ready() {
            planned.updates = metadata_batch::source_updates(&report.plan)?;
            planned.regroups = regroups_albums(&report.plan, add_only);
        } else {
            planned.held = Some(holds(&report.plan));
        }
        Ok(planned)
    })
    .await
    .context("planning task failed")??;
    let Planned {
        held,
        updates,
        mut skipped,
        remove_first,
        regroups,
    } = ready;
    let descriptor = serde_json::json!({"schema":"rustunes.run", "snapshot":snapshot_path,
        "journal":journal,"plan":plan,"dry_run":options.dry_run});
    private_write(
        &run.join("run.json"),
        &serde_json::to_vec_pretty(&descriptor)?,
    )?;
    File::open(&run)?.sync_all()?;
    if remove_first {
        let removed = Box::pin(remove_alone(&options, &saved, &journal, &run, engine)).await?;
        return Err(RemovedFirst(removed).into());
    }
    if let Some(holds) = held {
        // The removals go even so, as they would have before the sync.
        let removed = Box::pin(remove_alone(&options, &saved, &journal, &run, engine)).await?;
        let hint = hint(&holds, &options, coordination, &engine.command_options());
        engine.emit(Event::SyncBlocked(&SyncHolds { holds, hint }))?;
        let mut result = SyncResult::new(SyncOutcome::Blocked, &run, &plan, &journal, 0, 0);
        result.removed = removed;
        return Ok(result);
    }
    if !updates.is_empty() {
        // Schedule every session before any write: a sequence the receiver's
        // group rules cannot finish sends nothing.
        match metadata_batch::schedule_saved(
            &updates,
            &saved,
            &run.join("update-schedule"),
            &engine.control(options.seconds),
        ) {
            Ok(sessions) => engine.emit(Event::UpdatesScheduled {
                tracks: updates.len(),
                sessions: sessions.len(),
            })?,
            Err(error) => {
                let removed =
                    Box::pin(remove_alone(&options, &saved, &journal, &run, engine)).await?;
                engine.emit(Event::UpdatesRefused(&format!("{error:#}")))?;
                engine.emit(Event::SyncBlocked(&SyncHolds {
                    holds: Vec::new(),
                    hint: None,
                }))?;
                let mut result = SyncResult::new(SyncOutcome::Blocked, &run, &plan, &journal, 0, 0);
                result.removed = removed;
                return Ok(result);
            }
        }
    }
    if options.dry_run {
        // A supplied snapshot can be old; a live preflight makes this explicit.
        Box::pin(apply::run(
            apply::Options {
                plan: &plan,
                snapshot: &snapshot_path,
                journal: &journal,
                trace: &run.join("preflight"),
                host_name: options.host_name,
                dry_run: true,
            },
            engine,
        ))
        .await?;
        let mut result = SyncResult::new(SyncOutcome::Preflight, &run, &plan, &journal, 0, 0);
        result.skipped = skipped;
        return Ok(result);
    }
    // Retain exact source expectations before the audio phase changes the journal.
    let checked = saved_plan::load_sync_expectations(
        &plan,
        &snapshot_path,
        &journal,
        &engine.artist_settings()?,
        engine.assigned_credits(),
    )?;
    // With a batch size of one, only MP3s are batched (one per batch).
    let mut batched = Some(insert_batch::members(&checked, options.batch_size)?)
        .filter(|b| !b.members.is_empty());
    let mut covers = Vec::new();
    let protected_albums: std::collections::BTreeSet<_> = saved
        .catalog
        .tracks()
        .iter()
        .map(|t| t.album_sync_id)
        .collect();
    let bound_tracks: std::collections::BTreeSet<_> = checked
        .journal
        .as_ref()
        .map(|j| j.active_verified_bindings())
        .transpose()?
        .unwrap_or_default()
        .into_iter()
        .map(|b| b.content.track_pid)
        .collect();
    let albums_with_unmanaged_tracks: std::collections::BTreeSet<_> = saved
        .catalog
        .tracks()
        .iter()
        .filter(|t| !bound_tracks.contains(&t.sync_id))
        .map(|t| t.album_sync_id)
        .collect();
    let mut existing_covers_unverified = 0usize;
    for row in &checked.plan.sources {
        // Nothing of a skipped source is sent, its cover included.
        if matches!(row.decision, Decision::Skip { .. }) {
            continue;
        }
        if matches!(row.decision, Decision::Add { .. })
            && let Some(source) = checked
                .sources
                .mp3_tracks
                .iter()
                .find(|s| s.relative_path == row.relative_path)
        {
            // An insert batch sends it, with its cover.
            PreparedSource::read_expected(
                &checked.sources.base_directory.join(&source.relative_path),
                &source.source,
            )?
            .ensure_batch_insertion_allowed()?;
            continue;
        }
        if let Some(has_cover) = preserved_mpeg_keep(row, &checked.sources)? {
            existing_covers_unverified += usize::from(has_cover);
            continue;
        }
        if options.add_only
            && !matches!(row.decision, Decision::Add { .. })
            && !matches!(row.artwork, ArtworkDecision::PendingOwnedCover { .. })
        {
            if matches!(
                row.artwork,
                ArtworkDecision::PreservedExistingTrack {
                    source_cover_bytes: Some(_),
                    ..
                }
            ) {
                existing_covers_unverified += 1;
            }
            continue;
        }
        if matches!(row.artwork, ArtworkDecision::NoSourceCoverPreserveExisting) {
            continue;
        }
        // A kept or updated track's cover was verified when it was sent, and
        // the catalogue still registers it; `verify` reads it back.
        if matches!(row.artwork, ArtworkDecision::VerifiedJournalMatch { .. })
            && matches!(row.decision, Decision::Keep | Decision::Update { .. })
        {
            continue;
        }
        let source = checked
            .sources
            .tracks
            .iter()
            .find(|s| s.relative_path == row.relative_path)
            .context("planned source missing")?;
        let binding = checked
            .journal
            .as_ref()
            .map(|j| j.lookup_active_verified(&source.fingerprint.audio))
            .transpose()?
            .flatten();
        let managed = matches!(row.decision, Decision::Add { .. }) || binding.is_some();
        if managed {
            // Add-only keeps an album's image unless the new member's cover
            // is identical. A replacement's adding sync (the only one with a
            // coordination) sends the new source's cover as a plain sync
            // does: the user replaces the track, cover included.
            let preserve_album = match &row.decision {
                // Its album shows no cover to preserve.
                _ if matches!(row.artwork, ArtworkDecision::AlbumCoverMissing { .. }) => None,
                Decision::Add { album, .. }
                    if keeps_album_images(&options, coordination.is_some()) =>
                {
                    let id = u64::from_str_radix(&album.id, 16)?;
                    protected_albums.contains(&id).then_some(id)
                }
                Decision::Keep | Decision::Update { .. } => binding
                    .as_ref()
                    .and_then(|binding| {
                        saved
                            .catalog
                            .tracks()
                            .iter()
                            .find(|t| t.sync_id == binding.content.track_pid)
                    })
                    .map(|t| t.album_sync_id)
                    .filter(|id| albums_with_unmanaged_tracks.contains(id)),
                _ => None,
            };
            // The fresh sync after the batches runs this row's other action
            // and its cover, and adds, with its cover, a new track the
            // batches leave out (an ALAC beside a batched MP3 at a batch size
            // of one): its cover cannot be checked before its audio is sent.
            let fresh = row.managed_audio_replacement.is_some()
                || (batched.is_some() && matches!(row.decision, Decision::Add { .. }))
                || !matches!(
                    row.decision,
                    Decision::Add { .. } | Decision::Keep | Decision::Update { .. }
                );
            covers.push((
                checked.sources.base_directory.join(&source.relative_path),
                source.fingerprint.clone(),
                preserve_album,
                fresh,
            ));
        } else {
            existing_covers_unverified += 1;
        }
    }
    let mut batched_covers = 0;
    if let Some(batched) = batched.as_mut() {
        let keep_album_image = keeps_album_images(&options, coordination.is_some());
        for member in &mut batched.members {
            match batch_cover(
                protected_albums.contains(&member.album),
                matches!(member.audio, insert_batch::Audio::Alac { .. }),
                keep_album_image,
            ) {
                BatchCover::Carried => {}
                BatchCover::IfAlbumImage => member.keep_album_image = true,
                BatchCover::CoverStep => member.cover = None,
            }
        }
        batched_covers = batched.members.iter().filter(|m| m.cover.is_some()).count();
        let carried: Vec<_> = batched
            .members
            .iter()
            .map(|m| (m.source.as_path(), m.cover.is_some()))
            .collect();
        covers_after_batches(&mut covers, &carried);
    }
    if !covers.is_empty() || batched_covers > 0 {
        cover::require_decoder()?;
    }
    let additions = checked
        .plan
        .sources
        .iter()
        .filter(|row| matches!(row.decision, Decision::Add { .. }))
        .count();
    drop(checked);
    let mut covers_left_out = 0;
    let removed;
    let mut metadata_updates = match &mut batched {
        Some(batched) => {
            let added = add_in_batches(
                &options,
                coordination,
                engine,
                &saved,
                &journal,
                &run,
                &mut batched.members,
                batched.scope,
            )
            .await?;
            covers_left_out = added.covers_left_out;
            removed = added.removed;
            batched_covers -= covers_left_out + added.refused_covers;
            skipped.extend(added.refused);
            0
        }
        None => {
            // Removals sent alone change the phone under the plan: the sync
            // plans again without them, as when they must go first.
            if !options.removals.is_empty() {
                let removed =
                    Box::pin(remove_alone(&options, &saved, &journal, &run, engine)).await?;
                return Err(RemovedFirst(removed).into());
            }
            removed = 0;
            if whole_library_checked(pass, additions) {
                Box::pin(apply::run(
                    apply::Options {
                        plan: &plan,
                        snapshot: &snapshot_path,
                        journal: &journal,
                        trace: &run.join("audio"),
                        host_name: options.host_name,
                        dry_run: false,
                    },
                    engine,
                ))
                .await?
                .metadata_updates()
            } else {
                0
            }
        }
    };
    // This invocation's covers go before the fresh sync, which plans again
    // and so finds none of them pending.
    for (index, (source, fingerprint, preserve_album, _)) in covers.iter().enumerate() {
        engine.check()?;
        engine.emit(Event::CheckingCover {
            number: index + 1,
            total: covers.len(),
        })?;
        Box::pin(cover::run_retrying(
            cover::Options {
                file: source,
                snapshot: &snapshot_path,
                journal: &journal,
                trace: &run.join(format!("cover-{:04}", index + 1)),
                host_name: options.host_name,
                dry_run: false,
                expected_source: Some(fingerprint),
                preserve_album: *preserve_album,
                pending_cover_only: options.add_only,
            },
            engine,
        ))
        .await?;
    }
    let mut rest = None;
    if let Some(batched) = batched.as_ref().filter(|b| b.others > 0) {
        engine.emit(Event::SyncContinuing {
            remaining: batched.others,
        })?;
        // The fresh sync plans and sends the metadata updates as well; its
        // work joins this pass's result.
        let fresh = Box::pin(run_pass(
            Options {
                snapshot: None,
                batch_size: 1,
                pinned: None,
                removals: &[],
                ..options
            },
            coordination,
            engine,
            pass,
        ))
        .await?;
        if fresh.outcome == SyncOutcome::Completed {
            write_completion(&fresh)?;
        }
        rest = Some(fresh);
    } else if !updates.is_empty() {
        let directory = run.join("metadata");
        crate::engine::execution::native_insert::create_trace(&directory)?;
        metadata_updates += metadata_batch::update_all(
            &journal,
            &updates,
            coordination,
            &directory,
            options.host_name,
            || engine.control(options.seconds),
            |session, sessions| engine.emit(Event::MetadataBatchVerified { session, sessions }),
        )
        .await
        .with_context(|| {
            format!(
                "metadata updates stopped; evidence: {}",
                directory.display()
            )
        })?;
    }
    let mut result = SyncResult::new(
        SyncOutcome::Completed,
        &run,
        &plan,
        &journal,
        covers.len() + batched_covers,
        existing_covers_unverified,
    );
    result.metadata_updates_verified = metadata_updates;
    result.regrouped_albums = regroups && metadata_updates > 0;
    result.covers_left_out = covers_left_out;
    result.removed = removed;
    result.skipped = skipped;
    if let Some(rest) = rest {
        result.absorb(rest);
    }
    Ok(result)
}

/// Whether a pass sends through `apply`, which first checks that the whole
/// phone library is as the pass planned it. A cover pass that adds nothing
/// skips it: right after the run's edits the phone may still rewrite its
/// library on its own (renumbering, matching new artists), which that check
/// would refuse, and each cover and edit session checks what it changes.
fn whole_library_checked(pass: Pass, additions: usize) -> bool {
    pass == Pass::Sync || additions > 0
}

/// Whether an album on the phone keeps its image when this sync adds songs to
/// it. Not for a replacement, nor when each song is to have its own cover.
fn keeps_album_images(options: &Options<'_>, replacement: bool) -> bool {
    options.add_only && !options.song_covers && !replacement
}

/// Where a batch member's cover goes.
#[derive(Debug, PartialEq)]
enum BatchCover {
    /// With its audio.
    Carried,
    /// With its audio once its batch proves the album's image is these exact
    /// bytes; otherwise nowhere.
    IfAlbumImage,
    /// By the cover step after the batches.
    CoverStep,
}

/// A cover rides with its audio unless its album was on the phone before.
/// Then an ALAC's goes by the cover step, which under add-only proves the
/// album's image unchanged. That step sends no other format's cover, so such
/// a cover rides as well, and the album keeps its image or takes the new one,
/// as the step allows. An add-only sync that must keep the album's image
/// sends it only when the album already shows exactly this cover, as the
/// step requires of an ALAC's.
fn batch_cover(album_existed: bool, alac: bool, keep_album_image: bool) -> BatchCover {
    match (album_existed, alac, keep_album_image) {
        (false, _, _) | (true, false, false) => BatchCover::Carried,
        (true, true, _) => BatchCover::CoverStep,
        (true, false, true) => BatchCover::IfAlbumImage,
    }
}

/// Keep the covers this invocation runs after its batches: a batched member's
/// when its batch did not carry it, and the pending cover of a row nothing
/// else runs (a kept track whose batch was cut short before its cover step).
/// A row the fresh sync afterwards handles (`fresh`) gets its cover there.
/// `carried` pairs each batched source with whether its batch carries its
/// cover.
fn covers_after_batches<T>(
    covers: &mut Vec<(PathBuf, T, Option<u64>, bool)>,
    carried: &[(&Path, bool)],
) {
    covers.retain(|(source, _, _, fresh)| {
        match carried
            .iter()
            .find(|(member, _)| *member == source.as_path())
        {
            Some((_, carried)) => !carried,
            None => !fresh,
        }
    });
}

/// What the batches left out, and what they removed.
struct Added {
    /// Covers left out to keep their albums' images.
    covers_left_out: usize,
    /// Tracks the removal left to the sync, now removed.
    removed: usize,
    /// FLACs not sent, and how many of them had a cover.
    refused: Vec<Skipped>,
    refused_covers: usize,
}

/// Insert the plan's new tracks in verified batches, each planned again from a
/// fresh capture under `run/audio/batch-NNN`. FLACs go as ALACs converted from
/// them in a private temporary directory, which also loses what earlier runs
/// left there unless an unsettled batch still needs it.
#[allow(clippy::too_many_arguments)]
async fn add_in_batches(
    options: &Options<'_>,
    coordination: Option<CoordinationId>,
    engine: &Engine,
    saved: &snapshot::Snapshot,
    journal: &Path,
    run: &Path,
    members: &mut [insert_batch::Member],
    scope: [u8; 32],
) -> Result<Added> {
    let identity = Identity::for_saved_device(
        saved.identity.device_identifier_sha256,
        &music_protocol::catalogue::identity::parse(&saved.raw_preferences)?,
    )?;
    if !journal.join("journal.sqlite").try_exists()? {
        drop(Journal::create(journal, &identity)?);
    }
    let audio = run.join("audio");
    crate::engine::execution::native_insert::create_trace(&audio)?;
    let converter = if members.iter().any(|m| m.convert) {
        ensure!(
            options.plan_options.convert_flac,
            "internal error: the plan converts FLACs while convert_flac is off"
        );
        let ffmpeg =
            crate::engine::execution::flac_to_alac::require_ffmpeg().with_context(|| {
                format!(
                    "this plan sends FLAC songs as ALAC, which needs FFmpeg; {} and run again",
                    crate::engine::execution::flac_to_alac::INSTALL_FFMPEG
                )
            })?;
        // An outstanding input that cannot be read keeps every leftover.
        if let Ok(keep) =
            insert_batch::outstanding_sources(&Journal::open_read_only(journal, &identity)?)
        {
            crate::engine::execution::flac_to_alac::sweep(&keep)?;
        }
        let directory = crate::engine::execution::flac_to_alac::Directory::create()?;
        engine.emit(Event::ConvertingFlacs {
            directory: directory.path(),
        })?;
        Some(crate::engine::execution::flac_to_alac::Converter { ffmpeg, directory })
    } else {
        None
    };
    let mut added = Added {
        covers_left_out: 0,
        removed: 0,
        refused: Vec::new(),
        refused_covers: 0,
    };
    added.removed = insert_batch::add_all(
        journal,
        &identity,
        options.removals.to_vec(),
        members,
        scope,
        options.batch_size,
        coordination,
        &audio,
        options.host_name,
        || engine.control(options.seconds),
        converter.as_ref(),
        |settled, inserted, total| {
            engine.emit(Event::InsertBatchVerified {
                inserted,
                total,
                removed: settled.removed,
            })
        },
        |member| {
            added.covers_left_out += 1;
            engine.emit(Event::CoverLeftOut(&member.relative_path))
        },
        |member, error| {
            added.refused.push(Skipped {
                path: member.relative_path.clone(),
                code: "flac_conversion_failed",
                reason: "its conversion to ALAC failed its check (FFmpeg failed, or the ALAC did not decode to the FLAC's exact audio), so it was not sent. Check that the FLAC decodes cleanly, for example with `rustunes validate --decode`.".into(),
                detail: format!("{error:#}"),
                stage: SkipStage::Send,
            });
            added.refused_covers += usize::from(member.cover.is_some());
            engine.emit(Event::FlacRefused {
                source: &member.relative_path,
                reason: format!("{error:#}"),
            })
        },
    )
    .await
    .with_context(|| format!("batched insertion stopped; evidence: {}", audio.display()))?
    .1;
    if let Some(converter) = converter {
        converter.directory.finish()?;
    }
    Ok(added)
}

/// Send the tracks the removal left to this sync in removal batches of their
/// own, under `run/removal`, when no insert batch takes them. Returns how
/// many were removed.
async fn remove_alone(
    options: &Options<'_>,
    saved: &snapshot::Snapshot,
    journal: &Path,
    run: &Path,
    engine: &Engine,
) -> Result<usize> {
    if options.removals.is_empty() {
        return Ok(0);
    }
    let identity = Identity::for_saved_device(
        saved.identity.device_identifier_sha256,
        &music_protocol::catalogue::identity::parse(&saved.raw_preferences)?,
    )?;
    let directory = run.join("removal");
    crate::engine::execution::native_insert::create_trace(&directory)?;
    let settled = crate::engine::execution::removal_batch::remove_all(
        journal,
        &identity,
        options.removals,
        options.batch_size,
        None,
        &directory,
        options.host_name,
        || engine.control(options.seconds),
        |_, _, _| Ok(()),
    )
    .await
    .with_context(|| {
        format!(
            "the removal of the tracks left to this sync stopped; evidence: {}",
            directory.display()
        )
    })?;
    Ok(settled.iter().map(|b| b.removed).sum())
}

/// The refusals that hold `plan`, each with its plain reason.
fn holds(plan: &crate::engine::planning::additive::Plan) -> Vec<Hold> {
    let mut holds: Vec<_> = plan
        .journal_blockers
        .iter()
        .map(|blocker| Hold {
            path: None,
            code: blocker.clone(),
            reason: journal_reason(blocker),
        })
        .collect();
    for row in &plan.sources {
        if let Decision::Conflict { code, message } = &row.decision {
            // What holds the journal holds every new source: said once.
            if *code == "journal_reconciliation_required" && !plan.journal_blockers.is_empty() {
                continue;
            }
            holds.push(Hold {
                path: Some(row.relative_path.clone()),
                code: (*code).into(),
                reason: crate::engine::planning::additive::skip::reason(
                    row,
                    code,
                    message,
                    &plan.sources,
                ),
            });
        }
    }
    holds
}

/// A journal blocker (`additive::Plan::journal_blockers`) in plain words,
/// with what to do.
fn journal_reason(blocker: &str) -> String {
    match blocker {
        "outstanding_prepared_requires_resolution"
        | "outstanding_started_requires_reconciliation" => {
            "an earlier rustunes command was interrupted before it finished. Run that command again to finish it, then run this one again.".into()
        }
        _ => match blocker.strip_prefix("verified_binding_drift:") {
            // A song deleted on the phone is forgotten before planning
            // (`RunJournal`), except from a saved snapshot or an explicit
            // journal; `pull` forgets it, and settles a changed one.
            Some(track) => format!(
                "a song rustunes sent (track {track}) is no longer on the iPhone as rustunes sent it. Run `rustunes pull` to bring rustunes' records up to date, then run this again."
            ),
            None => format!(
                "rustunes' records for this iPhone hold unfinished work ({blocker}). Run the interrupted command again to finish it."
            ),
        },
    }
}

/// How to send the rest of a blocked sync without the sources that hold it:
/// only when sources alone hold it, and outside a replacement or saved plan,
/// which go on only as they began.
fn hint(
    holds: &[Hold],
    options: &Options<'_>,
    coordination: Option<CoordinationId>,
    connection: &str,
) -> Option<String> {
    // Refusals that hold every source alike.
    const WHOLE_RUN: [&str; 2] = ["journal_reconciliation_required", "mp3_journal_required"];
    let paths: Vec<_> = holds
        .iter()
        .map(|h| h.path.as_deref())
        .collect::<Option<_>>()?;
    if paths.is_empty()
        || coordination.is_some()
        || options.pinned.is_some()
        || holds.iter().any(|h| WHOLE_RUN.contains(&h.code.as_str()))
    {
        return None;
    }
    let excludes = paths
        .iter()
        .map(|path| {
            format!(
                "--exclude {}",
                crate::engine::execution::replace::quoted(path)
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    Some(if options.add_only {
        format!("To send the rest now, push again with {excludes}.")
    } else {
        format!(
            "To send the rest now without them, run `rustunes push{}{connection} {excludes}`: push sends new tracks only, and removes and updates nothing.",
            if options.selection.recursive {
                " --recursive"
            } else {
                ""
            }
        )
    })
}

/// Called only after the saved plan has been regenerated from the complete
/// snapshot and fresh source inspection. An MPEG Keep or Update has no cover
/// path: an exact file is kept as it is, and an owned file matched by its
/// frames keeps its audio and cover while its fields follow the source's tags
/// (sent with the metadata updates), as does a FLAC's ALAC this tool converted
/// and sent. Returns whether the source has a cover this run leaves
/// unverified.
fn preserved_mpeg_keep(
    row: &crate::engine::planning::additive::SourceDecision,
    sources: &crate::engine::planning::source_collection::SourceCollection,
) -> Result<Option<bool>> {
    let Some(mpeg) = &row.mp3 else {
        return Ok(None);
    };
    let retagged =
        matches!(&row.matches[..], [m] if m.match_basis == Some("owned_mpeg_frame_identity"));
    let converted = matches!(&row.matches[..], [m] if m.match_basis == Some("flac_conversion"));
    let owned = retagged || converted;
    ensure!(
        (matches!(row.decision, Decision::Keep)
            || owned && matches!(row.decision, Decision::Update { .. }))
            && (row.projected.is_none() || owned)
            && row.native_composer.is_none(),
        "MPEG sync only supports preserved Keep and owned Update decisions"
    );
    let source = sources
        .mp3_tracks
        .iter()
        .find(|s| s.relative_path == row.relative_path)
        .context("planned MPEG source missing")?;
    ensure!(
        &source.source == mpeg
            && row.source_file_bytes == Some(mpeg.fingerprint.file_bytes)
            && row.source_file_sha256.as_ref() == Some(&mpeg.fingerprint.full_file_sha256)
            && row.encoded_audio_sha256.as_ref() == Some(&mpeg.fingerprint.audio.sha256),
        "planned MPEG source facts differ"
    );
    ensure!(
        row.matches.len() == 1
            && row.matches[0].codec
                == if converted {
                    music_protocol::media::format::Format::Alac.codec_label()
                } else {
                    mpeg.format().codec_label()
                }
            && matches!(row.matches[0].ownership, "unowned" | "inserted_by_us")
            && row.matches[0].encoded_audio_equal != converted
            && if owned {
                row.matches[0].ownership == "inserted_by_us"
                    && !row.matches[0].full_container_equal
                    && row.matches[0].device_file_sha256.is_some()
            } else {
                row.matches[0].full_container_equal
                    && row.matches[0].match_basis == Some("full_file_equality_with_mpeg_layout")
            },
        "MPEG Keep lacks exact file evidence"
    );
    let ArtworkDecision::PreservedExistingTrack {
        source_cover_sha256,
        source_cover_bytes,
        ..
    } = &row.artwork
    else {
        anyhow::bail!("MPEG Keep cannot schedule an artwork action")
    };
    let cover = music_protocol::media::mpeg::cover_picture(&mpeg.artwork);
    ensure!(
        source_cover_sha256.as_ref() == cover.map(|p| &p.sha256)
            && *source_cover_bytes == cover.map(|p| p.bytes),
        "MPEG Keep cover facts differ"
    );
    Ok(Some(source_cover_bytes.is_some() && !owned))
}
#[cfg(test)]
mod tests {
    /// Only an update that moves a track whose cover can go to its album
    /// again into another album asks for the fresh pass that sends the
    /// covers such albums lack: an owned ALAC, with a verified cover or a
    /// cover sent in the same run's cover phase. An MP3's or a converted
    /// FLAC's cover is not sent again.
    #[test]
    fn only_edits_that_move_covered_alacs_between_albums_regroup_them() {
        use crate::engine::planning::{
            additive::{
                ArtworkDecision, Decision, ExistingMatch, FieldDifference, skip::tests::row,
            },
            change::tests::sync,
        };
        let update = |field| {
            let mut row = row("a.m4a", "unused", "unused");
            row.decision = Decision::Update {
                track_id: "0000000000000001".into(),
                changes: vec![FieldDifference {
                    field,
                    current: "old".into(),
                    desired: "new".into(),
                }],
            };
            row.artwork = ArtworkDecision::VerifiedJournalMatch {
                sha256: "aa".into(),
                bytes: 900,
                cache_id: 700,
            };
            row.matches = vec![ExistingMatch {
                track_id: "0000000000000001".into(),
                wire_id: "1".into(),
                path: "iTunes_Control/Music/F00/TEST.m4a".into(),
                codec: "alac",
                encoded_audio_equal: true,
                full_container_equal: true,
                match_basis: None,
                ownership: "inserted_by_us",
                catalog_differences: Vec::new(),
                canonicalized_fields: Vec::new(),
                device_file_sha256: None,
            }];
            row
        };
        for field in ["album", "album_artist", "compilation"] {
            assert!(
                super::regroups_albums(&sync(vec![update(field)]), false),
                "{field}"
            );
        }
        // An owned ALAC whose cover is sent or verified in the same run's
        // cover phase before metadata updates move it also needs a follow-up
        // album-cover pass; add-only does not send those covers.
        for artwork in [
            ArtworkDecision::SeparateUpdateNeeded {
                sha256: "aa".into(),
                bytes: 900,
            },
            ArtworkDecision::ExistingNeedsVerification {
                sha256: "aa".into(),
                bytes: 900,
                observed_cache_ids: vec![700],
            },
        ] {
            let mut same_run_cover = update("album");
            same_run_cover.artwork = artwork;
            let plan = sync(vec![same_run_cover]);
            assert!(super::regroups_albums(&plan, false));
            assert!(!super::regroups_albums(&plan, true));
        }
        for field in ["title", "artist", "genre", "year"] {
            assert!(
                !super::regroups_albums(&sync(vec![update(field)]), false),
                "{field}"
            );
        }
        assert!(!super::regroups_albums(
            &sync(vec![row("a.m4a", "x", "y")]),
            false
        ));
        // Without a verified cover, or not sent by this tool: no pass.
        let mut coverless = update("album");
        coverless.artwork = ArtworkDecision::UnavailableUntilSourceValidated;
        assert!(!super::regroups_albums(&sync(vec![coverless]), false));
        let mut theirs = update("album");
        theirs.matches[0].ownership = "unowned";
        assert!(!super::regroups_albums(&sync(vec![theirs]), false));
        // An MP3 (or a FLAC sent as ALAC, planned as one): no pass.
        let path = std::env::temp_dir().join(format!(
            "regroup-mpeg-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&path).unwrap();
        let mut frame = vec![0; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
        std::fs::write(path.join("song.mp3"), [frame.clone(), frame].concat()).unwrap();
        let sources = source_collection::inspect(
            &source_collection::select(&path, &SelectionOptions::default()).unwrap(),
        )
        .unwrap();
        std::fs::remove_dir_all(&path).unwrap();
        let mut mp3 = update("album");
        mp3.mp3 = Some(sources.mp3_tracks[0].source.clone());
        assert!(!super::regroups_albums(&sync(vec![mp3]), false));
    }

    /// A pass after the run's edits that adds nothing does not check the
    /// whole library first, which the phone may still be rewriting.
    #[test]
    fn a_cover_pass_that_adds_nothing_skips_the_whole_library_check() {
        assert!(super::whole_library_checked(super::Pass::Sync, 0));
        assert!(super::whole_library_checked(super::Pass::Sync, 2));
        assert!(super::whole_library_checked(super::Pass::Covers, 1));
        assert!(!super::whole_library_checked(super::Pass::Covers, 0));
    }

    #[test]
    fn cover_passes_repeat_while_they_regroup_up_to_the_bound() {
        assert!(super::another_cover_pass(true, 0));
        assert!(super::another_cover_pass(true, 1));
        assert!(!super::another_cover_pass(true, super::COVER_PASSES));
        assert!(!super::another_cover_pass(false, 1));
    }

    /// A sync's result, and an engine that records the events it reports.
    fn followed() -> (
        SyncResult,
        Engine,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    ) {
        let mut first = SyncResult::new(
            SyncOutcome::Completed,
            Path::new("/run/first"),
            Path::new("/run/first/plan.json"),
            Path::new("/journal"),
            1,
            4,
        );
        first.metadata_updates_verified = 3;
        first.regrouped_albums = true;
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&seen);
        let engine = Engine::new(crate::engine::test_engine().config, move |event| {
            log.lock().unwrap().push(match event {
                Event::AlbumCoversFollowing => "following".to_owned(),
                Event::AlbumCoversWaiting(why) => format!("waiting {why:?}"),
                Event::SyncFinished(_) => "finished".to_owned(),
                Event::SyncBlocked(_) => "blocked".to_owned(),
                _ => "other".to_owned(),
            });
            Ok(())
        });
        (first, engine, seen)
    }

    fn pass(outcome: SyncOutcome, covers: usize, regrouped: bool) -> SyncResult {
        let mut pass = SyncResult::new(
            outcome,
            Path::new("/run/next"),
            Path::new("/run/next/plan.json"),
            Path::new("/journal"),
            covers,
            4,
        );
        pass.regrouped_albums = regrouped;
        pass
    }

    #[tokio::test]
    async fn the_cover_pass_adds_its_work_to_the_sync() {
        let (mut result, engine, seen) = followed();
        let mut next = pass(SyncOutcome::Completed, 2, false);
        next.skipped.push(Skipped {
            path: "dropped.flac".into(),
            code: "flac_conversion_refused",
            reason: "it changed while it was sent".into(),
            detail: "it changed while it was sent".into(),
            stage: SkipStage::Send,
        });
        let mut next = Some(next);
        super::send_album_covers(&mut result, false, &engine, || {
            let next = next.take().unwrap();
            async move { Ok(next) }
        })
        .await
        .unwrap();
        assert_eq!(*seen.lock().unwrap(), ["following"]);
        assert_eq!(result.outcome, SyncOutcome::Completed);
        assert_eq!(result.managed_covers_verified, 3);
        assert_eq!(result.metadata_updates_verified, 3);
        // The library's unmanaged covers are counted once.
        assert_eq!(result.existing_unmanaged_covers_unverified, 4);
        assert_eq!(result.plan, Path::new("/run/first/plan.json"));
        assert!(!result.album_covers_waiting);
        // A source the pass dropped while sending it shows in the result.
        assert!(!result.sent_all());

        // `finish` writes `complete.json` from the finalized result, matching
        // the absorbed counts, skips and `album_covers_waiting`.
        let dir = std::env::temp_dir().join(format!(
            "sync-complete-json-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        result.run = dir.clone();
        result.album_covers_waiting = true;
        super::finish(&result, &engine).unwrap();
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("complete.json")).unwrap()).unwrap();
        assert_eq!(written["managed_covers_verified"], 3);
        assert_eq!(written["verified_metadata_updates"], 3);
        assert_eq!(written["album_covers_waiting"], true);
        assert_eq!(written["skipped"][0]["path"], "dropped.flac");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_failed_or_held_cover_pass_leaves_the_sync_done_with_a_notice() {
        // Failed: the first pass's result stands, with a notice.
        let (mut result, engine, seen) = followed();
        super::send_album_covers(&mut result, false, &engine, || async {
            Err(anyhow::anyhow!("the phone's library changed"))
        })
        .await
        .unwrap();
        assert_eq!(
            *seen.lock().unwrap(),
            ["following", "waiting Some(\"the phone's library changed\")"]
        );
        assert_eq!(result.outcome, SyncOutcome::Completed);
        assert_eq!(
            (
                result.managed_covers_verified,
                result.metadata_updates_verified
            ),
            (1, 3)
        );
        assert!(result.album_covers_waiting && result.ready() && !result.sent_all());
        // Held: the same, and the run is not held.
        let (mut result, engine, seen) = followed();
        super::send_album_covers(&mut result, false, &engine, || async {
            Ok(pass(SyncOutcome::Blocked, 0, false))
        })
        .await
        .unwrap();
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert!(seen.lock().unwrap()[1].starts_with("waiting Some(\"a fresh plan was held"));
        assert_eq!(result.outcome, SyncOutcome::Completed);
        assert!(result.album_covers_waiting);
        // Cancelled: the error stands.
        let (mut result, engine, _) = followed();
        engine
            .config
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(
            super::send_album_covers(&mut result, false, &engine, || async {
                Err(anyhow::anyhow!("cancelled"))
            })
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn cover_passes_stop_at_the_bound_and_a_saved_plan_only_says_so() {
        let (mut result, engine, seen) = followed();
        let mut passes = 0;
        super::send_album_covers(&mut result, false, &engine, || {
            passes += 1;
            async { Ok(pass(SyncOutcome::Completed, 1, true)) }
        })
        .await
        .unwrap();
        assert_eq!(passes, super::COVER_PASSES);
        assert_eq!(result.managed_covers_verified, 1 + super::COVER_PASSES);
        assert!(result.album_covers_waiting);
        assert_eq!(
            seen.lock().unwrap().last().unwrap(),
            "waiting Some(\"the album covers took more passes than a sync makes\")"
        );
        // `apply`: no pass, a plain notice.
        let (mut result, engine, seen) = followed();
        super::send_album_covers(&mut result, true, &engine, || async {
            unreachable!("a saved plan's run makes no cover pass")
        })
        .await
        .unwrap();
        assert_eq!(*seen.lock().unwrap(), ["waiting None"]);
        assert!(result.album_covers_waiting);
    }

    /// The cover pass's own plan, apply, held and finished reports stay
    /// quiet; its progress does not.
    #[test]
    fn a_quiet_engine_leaves_out_the_reports() {
        let (result, engine, seen) = followed();
        let quiet = engine.without_reports();
        quiet.emit(Event::SyncFinished(&result)).unwrap();
        quiet
            .emit(Event::SyncBlocked(&SyncHolds {
                holds: Vec::new(),
                hint: None,
            }))
            .unwrap();
        quiet.emit(Event::AlbumCoversFollowing).unwrap();
        assert_eq!(*seen.lock().unwrap(), ["following"]);
        engine.emit(Event::SyncFinished(&result)).unwrap();
        assert_eq!(seen.lock().unwrap().last().unwrap(), "finished");
    }

    /// What holds the journal is said once, in plain words with what to do,
    /// not again for every new source it holds; nothing sends people to
    /// `rustunes status`, which cannot show it.
    #[test]
    fn a_held_journal_is_explained_once_with_what_to_do() {
        use crate::engine::planning::{additive::skip::tests::row, change::tests::sync};
        let mut plan = sync(vec![
            row("new.m4a", "journal_reconciliation_required", "held"),
            row("other.m4a", "journal_reconciliation_required", "held"),
            row("twice.m4a", "multiple_existing_audio_matches", "held"),
        ]);
        plan.journal_blockers = vec![
            "outstanding_started_requires_reconciliation".into(),
            "verified_binding_drift:00000000000000aa".into(),
        ];
        let holds = holds(&plan);
        let shown: Vec<_> = holds
            .iter()
            .map(|h| (h.path.as_deref(), h.code.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                (None, "outstanding_started_requires_reconciliation"),
                (None, "verified_binding_drift:00000000000000aa"),
                (Some("twice.m4a"), "multiple_existing_audio_matches"),
            ]
        );
        assert_eq!(
            holds[0].reason,
            "an earlier rustunes command was interrupted before it finished. Run that command \
             again to finish it, then run this one again."
        );
        assert_eq!(
            holds[1].reason,
            "a song rustunes sent (track 00000000000000aa) is no longer on the iPhone as \
             rustunes sent it. Run `rustunes pull` to bring rustunes' records up to date, then \
             run this again."
        );
        assert!(holds.iter().all(|h| !h.reason.contains("status")));
        // Without a journal blocker, a source's own hold is shown.
        plan.journal_blockers.clear();
        assert_eq!(holds_of(&plan), ["new.m4a", "other.m4a", "twice.m4a"]);
    }

    fn holds_of(plan: &crate::engine::planning::additive::Plan) -> Vec<String> {
        holds(plan).into_iter().filter_map(|h| h.path).collect()
    }

    #[test]
    fn only_a_batch_undone_cleanly_plans_again() {
        let reason = "insert batch 7 added 96 of its 100 tracks";
        let cut = anyhow::Error::new(insert_batch::CutShort(reason.into(), 3))
            .context("batched insertion stopped; evidence: /run/audio");
        assert_eq!(
            cut_short(&cut).map(|c| (c.0.as_str(), c.1)),
            Some((reason, 3))
        );
        assert!(format!("{cut:#}").ends_with("run sync again for the rest"));
        let other = anyhow::anyhow!("insert batch 7 ended Started").context("stopped");
        assert!(cut_short(&other).is_none());
    }
    #[test]
    fn only_an_album_on_the_phone_keeps_a_cover_from_riding_freely() {
        // (album existed, ALAC, keep the album's image)
        for (case, route) in [
            ((false, true, true), BatchCover::Carried),
            ((false, false, true), BatchCover::Carried),
            ((true, true, false), BatchCover::CoverStep),
            ((true, true, true), BatchCover::CoverStep),
            ((true, false, false), BatchCover::Carried),
            ((true, false, true), BatchCover::IfAlbumImage),
        ] {
            assert_eq!(batch_cover(case.0, case.1, case.2), route, "{case:?}");
        }
    }
    #[test]
    fn a_kept_tracks_pending_cover_runs_after_the_batches() {
        let path = |name: &str| PathBuf::from(format!("/music/{name}.m4a"));
        let mut covers = vec![
            // Batched, and its batch carries the cover.
            (path("carried"), (), None, false),
            // Batched without its cover: its album was on the phone before.
            (path("stripped"), (), Some(9), false),
            // Kept: a batch cut short before its cover step left it pending.
            (path("kept"), (), None, false),
            // A managed audio replacement, which the fresh sync afterwards runs.
            (path("replaced"), (), None, true),
        ];
        let (carried, stripped) = (path("carried"), path("stripped"));
        covers_after_batches(
            &mut covers,
            &[(carried.as_path(), true), (stripped.as_path(), false)],
        );
        assert_eq!(
            covers.iter().map(|c| c.0.clone()).collect::<Vec<_>>(),
            [path("stripped"), path("kept")]
        );
    }

    #[tokio::test]
    async fn managed_audio_plan_ordinary_sync_dry_and_saved_loader_share_internal_context() {
        crate::engine::planning::additive::check_managed_audio_ordinary_entrypoint(
            |source, state, snapshot| async move {
                crate::engine::offline_test_engine(Path::new("/nonexistent/usbmuxd"))
                    .sync(Options {
                        source: &source,
                        state: &state,
                        snapshot: Some(&snapshot),
                        journal: None,
                        selection: &Default::default(),
                        host_name: "offline-test",
                        dry_run: true,
                        seconds: 5,
                        add_only: false,
                        song_covers: false,
                        batch_size: 1,
                        plan_options: &Default::default(),
                        pinned: None,
                        library: None,
                        removals: &[],
                        leftover_files: None,
                    })
                    .await
                    .map(|result| result.ready())
            },
        )
        .await;
    }

    use super::*;
    use crate::{
        engine::planning::additive::{ExistingMatch, SourceDecision},
        engine::planning::source_collection,
    };
    #[test]
    fn exact_mpeg_keep_bypasses_alac_cover_lookup_without_claiming_ownership() {
        let path = std::env::temp_dir().join(format!(
            "mpeg-sync-route-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&path).unwrap();
        let mut frame = vec![0; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
        std::fs::write(path.join("song.mp3"), [frame.clone(), frame].concat()).unwrap();
        let sources = source_collection::inspect(
            &source_collection::select(&path, &SelectionOptions::default()).unwrap(),
        )
        .unwrap();
        assert!(sources.tracks.is_empty());
        let mp3 = sources.mp3_tracks[0].source.clone();
        let mut row = SourceDecision {
            relative_path: "song.mp3".into(),
            managed_audio_replacement: None,
            source_file_bytes: Some(mp3.fingerprint.file_bytes),
            source_file_sha256: Some(mp3.fingerprint.full_file_sha256.clone()),
            encoded_audio_sha256: Some(mp3.fingerprint.audio.sha256.clone()),
            projected: None,
            mp3: Some(mp3),
            mp3_insertion: None,
            convert_flac: false,
            apple_music_artist_id: None,
            validation_issues: Vec::new(),
            matches: vec![ExistingMatch {
                track_id: "0000000000001234".into(),
                wire_id: "4660".into(),
                path: "iTunes_Control/Music/F00/TEST.mp3".into(),
                codec: "mpeg1_layer3",
                encoded_audio_equal: true,
                full_container_equal: true,
                match_basis: Some("full_file_equality_with_mpeg_layout"),
                ownership: "unowned",
                catalog_differences: Vec::new(),
                canonicalized_fields: Vec::new(),
                device_file_sha256: None,
            }],
            artwork: ArtworkDecision::PreservedExistingTrack {
                source_cover_sha256: None,
                source_cover_bytes: None,
                observed_cache_ids: Vec::new(),
            },
            native_composer: None,
            decision: Decision::Keep,
        };
        assert_eq!(preserved_mpeg_keep(&row, &sources).unwrap(), Some(false));
        row.matches[0].ownership = "inserted_by_us";
        assert_eq!(preserved_mpeg_keep(&row, &sources).unwrap(), Some(false));
        row.matches[0].ownership = "unproven";
        assert!(preserved_mpeg_keep(&row, &sources).is_err());
        row.matches[0].ownership = "unowned";
        row.matches[0].full_container_equal = false;
        assert!(preserved_mpeg_keep(&row, &sources).is_err());
        row.matches[0].full_container_equal = true;
        // An Update only for an owned file matched by its frames.
        row.decision = Decision::Update {
            track_id: "0000000000001234".into(),
            changes: Vec::new(),
        };
        assert!(preserved_mpeg_keep(&row, &sources).is_err());
        row.matches[0].match_basis = Some("owned_mpeg_frame_identity");
        row.matches[0].full_container_equal = false;
        assert!(preserved_mpeg_keep(&row, &sources).is_err());
        row.matches[0].ownership = "inserted_by_us";
        assert!(preserved_mpeg_keep(&row, &sources).is_err());
        row.matches[0].device_file_sha256 = Some("1".repeat(64));
        assert_eq!(preserved_mpeg_keep(&row, &sources).unwrap(), Some(false));
        row.decision = Decision::Keep;
        assert_eq!(preserved_mpeg_keep(&row, &sources).unwrap(), Some(false));
        row.artwork = ArtworkDecision::PendingOwnedCover {
            sha256: "0".repeat(64),
            bytes: 1,
        };
        assert!(preserved_mpeg_keep(&row, &sources).is_err());
        row.mp3 = None;
        assert_eq!(preserved_mpeg_keep(&row, &sources).unwrap(), None);
        std::fs::remove_dir_all(path).unwrap();
    }
}
