//! Saved-only planning. The returned serialized bytes are exactly the bytes
//! persisted for later reconstruction; a plan never grants write authority.
use super::{Engine, Event, SelectionOptions};
use crate::{engine::state::journal, engine::state::snapshot};
use anyhow::{Context, Result, ensure};
use music_protocol::catalogue::identity;
use music_protocol::protocol::trace::private_write;
use std::{fs::File, path::Path, time::Instant};

/// The Apple Music artist ID each album artist's new M4A songs send.
pub type ArtistIds =
    std::collections::BTreeMap<String, crate::engine::planning::artist_links::AppleMusicArtistId>;

/// Transfer-time settings that shape what a plan sends: FLAC-to-ALAC
/// conversion (`config convert-flac`) and Apple Music artist links
/// (`config link-artists`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanOptions {
    /// The `convert-flac` setting: plan FLAC additions as ALACs converted
    /// from them.
    pub convert_flac: bool,
    /// The `link-artists` setting's answers: the Apple Music artist ID each
    /// album artist's new M4A songs send. Empty while it is off.
    pub apple_music_artist_ids: ArtistIds,
}

impl PlanOptions {
    /// Transfer-time options recorded on a saved plan or change plan.
    pub(crate) fn from_saved_plan(saved: &serde_json::Value) -> Result<Self> {
        let convert_flac = match saved.get("convert_flac") {
            None => false,
            Some(value) => value.as_bool().context("invalid FLAC conversion policy")?,
        };
        let apple_music_artist_ids: ArtistIds = match saved.get("apple_music_artist_ids") {
            None => ArtistIds::new(),
            Some(value) => serde_json::from_value(value.clone()).context("invalid artist IDs")?,
        };
        Ok(Self {
            convert_flac,
            apple_music_artist_ids,
        })
    }
}

pub struct PlanRequest<'a> {
    pub source: &'a Path,
    pub snapshot: &'a Path,
    pub journal: Option<&'a Path>,
    pub output: Option<&'a Path>,
    pub selection: &'a SelectionOptions,
    pub add_only: bool,
    pub plan_options: &'a PlanOptions,
}
pub struct PlanResult {
    pub add_only: bool,
    pub plan: additive::Plan,
    pub serialized: Vec<u8>,
    pub additions: usize,
    pub matched: usize,
    pub updates: usize,
    pub conflicts: usize,
    /// Sources the plan leaves out (`additive::skip`); the rest goes on
    /// without them.
    pub skipped: usize,
    pub source_exclusions: usize,
}
impl PlanResult {
    pub fn ready(&self) -> bool {
        !self.plan.has_conflicts()
    }
}

pub(super) fn run(request: PlanRequest<'_>, engine: &Engine) -> Result<PlanResult> {
    engine.check()?;
    engine.artist_settings()?;
    if let Some(output) = request.output {
        ensure!(
            !output.try_exists()?,
            "plan output already exists; choose a new file"
        );
    }
    engine.emit(Event::ReadingSavedSnapshot)?;
    let snapshot = snapshot::open(request.snapshot)?;
    let library = identity::parse(&snapshot.raw_preferences)?;
    let identity =
        journal::Identity::for_saved_device(snapshot.identity.device_identifier_sha256, &library)?;
    let journal = request
        .journal
        .map(|p| journal::Journal::open_read_only(p, &identity))
        .transpose()?;
    let selection = source_collection::select(request.source, request.selection)?;
    let mut last = Instant::now();
    let mut sources = source_collection::inspect_with_progress(&selection, |done, total| {
        engine.check()?;
        if done == 0 || done == total || last.elapsed().as_secs() >= 5 {
            engine.emit(Event::InspectingSources { done, total })?;
            last = Instant::now();
        }
        Ok(())
    })?;
    sources.apply_plan_options(request.plan_options);
    engine.assign_credits(&mut sources, request.add_only.then_some(&snapshot.catalog))?;
    let candidates = candidates::generate(&sources, &snapshot.catalog, journal.as_ref())?;
    engine.emit(Event::ComparingSources)?;
    let plan = additive::build_from_snapshot(
        &sources,
        &snapshot,
        journal.as_ref().map(|journal| additive::JournalEvidence {
            journal,
            identity: &identity,
        }),
        &candidates,
        request.add_only,
    )?;
    let counts = plan.decision_counts();
    let mut serialized = serde_json::to_vec_pretty(&plan)?;
    serialized.push(b'\n');
    engine.check()?;
    if let Some(path) = request.output {
        private_write(path, &serialized)?;
        File::open(
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?
        .sync_all()?;
        engine.emit(Event::PlanSaved(path))?;
    }
    Ok(PlanResult {
        add_only: request.add_only,
        plan,
        serialized,
        additions: counts.additions,
        matched: counts.matched,
        updates: counts.updates,
        conflicts: counts.conflicts,
        skipped: counts.skipped,
        source_exclusions: sources.exclusions.len(),
    })
}

pub(crate) mod additive;
pub(crate) mod artist_links;
pub(crate) mod artists;
pub(crate) mod candidates;
pub(crate) mod change;
pub(crate) mod collections;
pub(crate) mod metadata_edit;
pub(crate) mod metadata_intent;
pub(crate) mod removal;
pub(crate) mod saved_plan;
pub(crate) mod source_collection;
pub(crate) mod source_reads;
pub(crate) mod source_validation;
