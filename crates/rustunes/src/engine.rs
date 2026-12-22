//! Typed synchronization entry points, independent of command-line parsing and
//! presentation. Requests describe intent; persisted attempts and native permit
//! types continue to control device writes and verified completion.
use anyhow::{Result, ensure};
use std::{
    collections::BTreeMap,
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::time::Instant;

mod events;
pub mod model;
mod observation;
pub use observation::Observation;
pub(crate) mod planning;
pub(crate) mod state;
pub(crate) mod verification;
pub use crate::engine::execution::cover::Options as CoverRequest;
pub use crate::engine::execution::delete::{
    Confirmation as DeletionConfirmation, Event as DeletionEvent, Mode as DeletionMode,
    Options as DeletionRequest, Outcome as DeletionOutcome, ParseTrackIdError,
    Report as DeletionResult, TrackId,
};
pub use crate::engine::execution::device::{
    Config as DeviceConfig, Event as DeviceEvent, NoUsbPhone, START_USBMUXD,
};
pub use crate::engine::execution::leftover_files::{LeftoverFile, LeftoverOffer, total_bytes};
pub use crate::engine::execution::sync::Options as SyncRequest;
pub use crate::engine::planning::source_collection::SelectionOptions;
pub use crate::engine::recovery::resume::{
    Kind as RecoveryKind, Options as RecoveryRequest, Report as RecoveryResult,
};
pub use crate::engine::verification::artwork::COVERS_UNCHECKABLE;
pub use crate::engine::verification::journal::{AudioStatus, Report as VerificationResult};
pub use events::Event;
pub use execution::change::{Outcome as ChangeApplyOutcome, Request as ChangeApplyRequest};
pub use execution::init::{
    Outcome as InitOutcome, Plan as InitPlan, Request as InitRequest, plan_json as init_plan_json,
};
pub use execution::pull::{
    NOT_IN_LIBRARY, PhoneTrack as PulledTrack, Report as PullResult, Request as PullRequest,
};
pub use execution::replace::{
    Kind as ReplaceKind, Outcome as ReplaceOutcome, Preview as ReplacePreview,
    Removal as ReplaceRemoval, Request as ReplaceRequest,
};
pub use planning::artists::{AlbumArtistMode, Settings as ArtistSettings};
pub use planning::change::{
    Action as ChangeAction, ChangePlan, Pinned as ChangePins, Planned as ChangePlanned,
    Request as ChangePlanRequest,
};
pub use planning::metadata_intent::{
    MetadataIntent, MetadataPlan, MetadataPlanRequest, MetadataPlanResult, MetadataRequestDocument,
    MetadataWireCandidate,
};
pub use planning::{ArtistIds, PlanOptions, PlanRequest, PlanResult};
pub use verification::VerificationRequest;

/// Reads the artist settings a run sends with, the first time a plan needs
/// them; the engine then keeps them for the rest of the run.
pub type ArtistSettingsLoader = fn() -> Result<ArtistSettings>;

/// Explicit execution dependencies. `None` retains each operation's existing
/// phase deadline; a supplied deadline may only shorten those bounds.
#[derive(Clone)]
pub struct Config {
    pub device: DeviceConfig,
    pub deadline: Option<Instant>,
    pub cancelled: Arc<AtomicBool>,
    /// Where the run's artist settings come from. They are read only when a
    /// plan needs them, so a setting that cannot be used stops only the
    /// commands that send artists.
    pub artists: ArtistSettingsLoader,
}

type Observer = Arc<dyn for<'a> Fn(Event<'a>) -> Result<()> + Send + Sync>;
tokio::task_local! { static CURRENT_OBSERVER: Observer; }

/// Observe a nested engine mechanism without granting it command-line coupling.
pub(crate) fn observe(event: Event<'_>) -> Result<()> {
    CURRENT_OBSERVER
        .try_with(|observer| observer(event))
        .unwrap_or(Ok(()))
}

/// Run synchronous work with `observer` installed as the event sink, without
/// configuring a phone or engine.
pub(crate) fn with_observer<T>(
    observer: impl for<'a> Fn(Event<'a>) -> Result<()> + Send + Sync + 'static,
    work: impl FnOnce() -> T,
) -> T {
    CURRENT_OBSERVER.sync_scope(Arc::new(observer), work)
}

/// Report a warning the run goes on past to the observer; where none is
/// installed, print `fallback` on stderr instead.
pub(crate) fn warn(event: Event<'_>, fallback: impl FnOnce() -> String) {
    if CURRENT_OBSERVER
        .try_with(|observer| {
            let _ = observer(event);
        })
        .is_err()
    {
        eprintln!("{}", fallback());
    }
}

/// A concrete engine with caller-owned cancellation and an observation sink.
/// It never resolves CLI configuration, writes terminal output, or selects an
/// exit status. Observer callbacks must return normally; they convey no authority.
#[derive(Clone)]
pub struct Engine {
    config: Config,
    observer: Observer,
    /// The artist settings, once read (`Config::artists`).
    artists: Arc<std::sync::OnceLock<ArtistSettings>>,
    /// Precomputed full-library credits carried into a narrowed adding sync
    /// (changed-audio replacement), so replaced tracks keep their album's
    /// shared album artist.
    assigned_credits: Option<Arc<BTreeMap<String, planning::artists::Assigned>>>,
}

impl Engine {
    pub fn new(
        config: Config,
        observer: impl for<'a> Fn(Event<'a>) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            config,
            observer: Arc::new(observer),
            artists: Arc::default(),
            assigned_credits: None,
        }
    }
    /// Pre-populate the artist settings already read for this run, so
    /// [`Self::artist_settings`] does not read `config.json` a second time.
    pub fn with_artist_settings(self, settings: ArtistSettings) -> Self {
        if self.artists.set(settings).is_ok()
            && let Some(settings) = self.artists.get()
        {
            tracing::info!(
                album_artist = settings.album_artist.as_str(),
                separator = ?settings.separator,
                "artist settings"
            );
        }
        self
    }
    /// How this run sends artists: read once, then the same for the whole
    /// run, every pass of a sync included.
    pub(crate) fn artist_settings(&self) -> Result<ArtistSettings> {
        if let Some(settings) = self.artists.get() {
            return Ok(settings.clone());
        }
        let loaded = (self.config.artists)()?;
        let settings = self.artists.get_or_init(|| loaded);
        tracing::info!(
            album_artist = settings.album_artist.as_str(),
            separator = ?settings.separator,
            "artist settings"
        );
        Ok(settings.clone())
    }
    /// A clone of this engine carrying precomputed full-library credits for a
    /// narrowed selection (`replace::adding_context`).
    pub(crate) fn with_assigned_credits(
        &self,
        credits: BTreeMap<String, planning::artists::Assigned>,
    ) -> Self {
        Self {
            assigned_credits: Some(Arc::new(credits)),
            ..self.clone()
        }
    }
    pub(crate) fn assigned_credits(
        &self,
    ) -> Option<&BTreeMap<String, planning::artists::Assigned>> {
        self.assigned_credits.as_deref()
    }
    /// Credit `sources` under this run's artist settings, applying carried
    /// full-library credits when set (`with_assigned_credits`).
    pub(crate) fn assign_credits(
        &self,
        sources: &mut planning::source_collection::SourceCollection,
        phone: Option<&music_protocol::catalogue::sqlite::Catalog>,
    ) -> Result<()> {
        let settings = self.artist_settings()?;
        match self.assigned_credits() {
            Some(assigned) => sources.apply_assigned_credits(&settings, assigned),
            None => sources.assign_credits(&settings, phone),
        }
        Ok(())
    }
    pub fn quiet(config: Config) -> Self {
        Self::new(config, |_| Ok(()))
    }
    pub fn plan(&self, request: PlanRequest<'_>) -> Result<PlanResult> {
        self.with_observer(|| planning::run(request, self))
    }
    /// Plan a sync that removes tracks before adding, offline from a saved
    /// snapshot (`plan --remove-missing`, `--add-remove`, `--replace-changed`
    /// or `--replace-library`).
    pub fn plan_change(&self, request: ChangePlanRequest<'_>) -> Result<ChangePlanned> {
        self.with_observer(|| planning::change::run(request, self))
    }
    pub fn plan_metadata(&self, request: MetadataPlanRequest<'_>) -> Result<MetadataPlanResult> {
        self.with_observer(|| planning::metadata_intent::run(request, self))
    }
    pub async fn delete(
        &self,
        request: DeletionRequest,
        mode: DeletionMode,
        confirm: &mut impl FnMut(DeletionConfirmation<'_>) -> Result<bool>,
    ) -> Result<DeletionResult> {
        self.check()?;
        self.scope(Box::pin(crate::engine::execution::delete::run(
            request,
            mode,
            self.selected_device(),
            self,
            confirm,
        )))
        .await
    }
    pub async fn recover<'a>(&'a self, mut request: RecoveryRequest<'a>) -> Result<RecoveryResult> {
        self.check()?;
        if let Some(selected) = self.selected_device() {
            ensure!(
                request
                    .selected_device
                    .is_none_or(|value| value == selected),
                "recovery device differs from engine configuration"
            );
            request.selected_device = Some(selected);
        }
        self.scope(Box::pin(crate::engine::recovery::resume::run(
            request, self,
        )))
        .await
    }
    pub(crate) fn selected_device(&self) -> Option<&str> {
        self.config.device.selected_device()
    }
    /// The connection options a printed follow-up command needs
    /// (`DeviceConfig::command_options`).
    pub(crate) fn command_options(&self) -> String {
        self.config.device.command_options()
    }
    pub async fn verify(&self, request: VerificationRequest<'_>) -> Result<VerificationResult> {
        self.check()?;
        self.scope(Box::pin(verification::run(request, self))).await
    }
    // Keep concrete workflow state off the caller's stack before wrapping it in
    // task-local scopes. Ordinary frontend futures may compose several calls.
    /// Remove tracks and add the sources again as one replacement
    /// coordination (`sync --replace-library` or `--replace-changed`).
    pub async fn replace(
        &self,
        request: ReplaceRequest<'_>,
        confirm: &mut impl FnMut(ReplacePreview<'_>) -> Result<bool>,
    ) -> Result<ReplaceOutcome> {
        self.check()?;
        self.scope(Box::pin(crate::engine::execution::replace::run(
            request, self, confirm,
        )))
        .await
    }
    pub async fn sync(&self, request: SyncRequest<'_>) -> Result<SyncResult> {
        self.check()?;
        self.scope(Box::pin(crate::engine::execution::sync::run(request, self)))
            .await
    }
    /// Apply a saved plan: rebuild it exactly, then run its removal, if it
    /// has one, and the sync after it from fresh captures, each step pinned
    /// to the plan. `confirm` sees the plan before anything is removed.
    pub async fn apply_change(
        &self,
        request: ChangeApplyRequest<'_>,
        confirm: &mut impl FnMut(&ChangePlan) -> Result<bool>,
    ) -> Result<ChangeApplyOutcome> {
        self.check()?;
        self.scope(Box::pin(crate::engine::execution::change::run(
            request, self, confirm,
        )))
        .await
    }
    /// Write the journal from a fresh capture, carrying an earlier journal
    /// forward (`rustunes pull`). Nothing is sent to the phone.
    pub async fn pull(&self, request: PullRequest<'_>) -> Result<PullResult> {
        self.check()?;
        self.scope(Box::pin(execution::pull::run(request, self)))
            .await
    }
    /// Prepare an iPhone no computer has synced (`rustunes init`). `confirm`
    /// sees the plan before anything is written to the phone.
    pub async fn init(
        &self,
        request: InitRequest<'_>,
        confirm: &mut impl FnMut(&InitPlan) -> Result<bool>,
    ) -> Result<InitOutcome> {
        self.check()?;
        self.scope(Box::pin(execution::init::run(request, self, confirm)))
            .await
    }
    /// Inspect what the phone holds for music syncing (`rustunes device
    /// check`), read-only. `trace` becomes a new private directory holding
    /// the database copy. The report never includes the library identity.
    pub async fn check_device(&self, state: &Path, trace: &Path) -> Result<serde_json::Value> {
        self.check()?;
        self.scope(Box::pin(async {
            let provider = tokio::time::timeout(
                std::time::Duration::from_secs(15),
                execution::device::provider(),
            )
            .await
            .map_err(|_| anyhow::anyhow!("timed out discovering the device"))??;
            let deadline = self.control(120).deadline;
            let inspection = verification::readiness::inspect(&provider, trace, deadline).await?;
            let device = state::journal::device_binding(&provider.udid)?;
            let record = state::init_record::load(state, &device)?;
            let readiness = inspection.readiness(record.as_ref())?;
            Ok(inspection.report(&readiness))
        }))
        .await
    }
    pub async fn cover(&self, request: CoverRequest<'_>) -> Result<CoverResult> {
        self.check()?;
        self.scope(Box::pin(crate::engine::execution::cover::run_retrying(
            request, self,
        )))
        .await
    }
    /// Scope an engine operation or CLI command to this explicit device
    /// configuration. Nested engines remain isolated from one another.
    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        let observer = Arc::clone(&self.observer);
        CURRENT_OBSERVER
            .scope(
                Arc::clone(&self.observer),
                crate::engine::execution::device::scope_with_observer(
                    self.config.device.clone(),
                    move |event| observer(Event::Device(event)),
                    future,
                ),
            )
            .await
    }
    /// This engine with an observer that leaves out the plan, apply and sync
    /// reports and a held sync's refusal: for a pass whose results the run
    /// reports as its own (`sync::send_album_covers`).
    pub(crate) fn without_reports(&self) -> Self {
        let observer = Arc::clone(&self.observer);
        Self {
            config: self.config.clone(),
            observer: Arc::new(move |event| match event {
                Event::PlanSaved(_)
                | Event::PlanReady(_)
                | Event::ApplyFinished(_)
                | Event::SyncBlocked(_)
                | Event::SyncFinished(_) => Ok(()),
                event => observer(event),
            }),
            artists: Arc::clone(&self.artists),
            assigned_credits: self.assigned_credits.clone(),
        }
    }
    /// Install this observer for synchronous work, including an explicitly
    /// cloned engine moved into a blocking task. The guard restores outer scope.
    pub(crate) fn with_observer<T>(&self, work: impl FnOnce() -> T) -> T {
        CURRENT_OBSERVER.sync_scope(Arc::clone(&self.observer), work)
    }
    pub(crate) fn emit(&self, event: Event<'_>) -> Result<()> {
        (self.observer)(event)
    }
    pub(crate) fn check(&self) -> Result<()> {
        ensure!(
            !self.config.cancelled.load(Ordering::Relaxed),
            "insertion cancelled; reconcile any Started attempt"
        );
        ensure!(
            self.config
                .deadline
                .is_none_or(|deadline| Instant::now() < deadline),
            "original insertion deadline expired"
        );
        Ok(())
    }
    pub(crate) fn control(&self, seconds: u64) -> crate::engine::execution::native_insert::Control {
        let deadline = Instant::now() + std::time::Duration::from_secs(seconds);
        crate::engine::execution::native_insert::Control {
            deadline: self
                .config
                .deadline
                .map_or(deadline, |outer| deadline.min(outer)),
            cancelled: Arc::clone(&self.config.cancelled),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApplyResult {
    Preflight {
        additions: usize,
    },
    Unchanged,
    Completed {
        additions: usize,
    },
    PreflightSourceChanges {
        additions: usize,
        metadata_updates: usize,
    },
}
impl ApplyResult {
    pub fn metadata_updates(self) -> usize {
        match self {
            Self::PreflightSourceChanges {
                metadata_updates, ..
            } => metadata_updates,
            _ => 0,
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CoverResult {
    Unchanged,
    Planned {
        track_id: u64,
        cache_id: u32,
        bytes: usize,
    },
    Verified,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyncOutcome {
    Blocked,
    Preflight,
    Completed,
}
#[derive(Debug)]
pub struct SyncResult {
    pub outcome: SyncOutcome,
    pub run: PathBuf,
    pub plan: PathBuf,
    pub journal: PathBuf,
    pub managed_covers_verified: usize,
    pub existing_unmanaged_covers_unverified: usize,
    pub metadata_updates_verified: usize,
    /// New covers add-only left out because their album shows another image.
    pub covers_left_out: usize,
    /// The sources the sync left out, or a dry run would leave out.
    pub skipped: Vec<Skipped>,
    /// Tracks the removal before the sync left it, which it removed
    /// (`SyncRequest::removals`).
    pub removed: usize,
    /// Its verified metadata updates moved a track whose cover can go to
    /// its album again into another album, which may show no cover until
    /// one is sent.
    pub regrouped_albums: bool,
    /// Albums its edits moved tracks into may still show no cover: the next
    /// sync sends their covers.
    pub album_covers_waiting: bool,
}
impl SyncResult {
    pub fn ready(&self) -> bool {
        self.outcome != SyncOutcome::Blocked
    }
    /// Whether everything the run set out to send was sent: no source the
    /// plan kept was dropped while it was being sent, and no album cover was
    /// left for the next sync.
    pub fn sent_all(&self) -> bool {
        !self.album_covers_waiting && !self.skipped.iter().any(|s| s.stage == SkipStage::Send)
    }
    /// Take in a later pass of the same run: what it sent adds to this
    /// pass's, and the sources it left out join this pass's. The outcome,
    /// and the unmanaged covers counted on the phone, stay this pass's.
    pub(crate) fn absorb(&mut self, later: SyncResult) {
        self.managed_covers_verified += later.managed_covers_verified;
        self.metadata_updates_verified += later.metadata_updates_verified;
        self.covers_left_out += later.covers_left_out;
        self.removed += later.removed;
        self.regrouped_albums |= later.regrouped_albums;
        self.album_covers_waiting |= later.album_covers_waiting;
        for skipped in later.skipped {
            if !self.skipped.iter().any(|s| s.path == skipped.path) {
                self.skipped.push(skipped);
            }
        }
    }
    pub(crate) fn new(
        outcome: SyncOutcome,
        run: &Path,
        plan: &Path,
        journal: &Path,
        managed: usize,
        unmanaged: usize,
    ) -> Self {
        Self {
            outcome,
            run: run.into(),
            plan: plan.into(),
            journal: journal.into(),
            managed_covers_verified: managed,
            existing_unmanaged_covers_unverified: unmanaged,
            metadata_updates_verified: 0,
            covers_left_out: 0,
            skipped: Vec::new(),
            removed: 0,
            regrouped_albums: false,
            album_covers_waiting: false,
        }
    }
}

/// A source a sync left out, and why.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Skipped {
    /// Relative to the source root.
    pub path: String,
    pub code: &'static str,
    /// Why, in plain words, and what to do.
    pub reason: String,
    /// The refusal in full.
    pub detail: String,
    pub stage: SkipStage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipStage {
    /// The plan left it out (`additive::Decision::Skip`).
    Plan,
    /// It was dropped while being sent: its FLAC's conversion failed.
    Send,
}

impl Skipped {
    /// The plan's skipped sources.
    pub(crate) fn planned(plan: &crate::engine::planning::additive::Plan) -> Vec<Self> {
        plan.sources
            .iter()
            .filter_map(|row| match &row.decision {
                crate::engine::planning::additive::Decision::Skip {
                    code,
                    reason,
                    message,
                    ..
                } => Some(Self {
                    path: row.relative_path.clone(),
                    code,
                    reason: reason.clone(),
                    detail: message.clone(),
                    stage: SkipStage::Plan,
                }),
                _ => None,
            })
            .collect()
    }
}

/// What holds a sync before anything is sent.
pub struct SyncHolds {
    /// Each refusal that holds it.
    pub holds: Vec<Hold>,
    /// How to send the rest without the sources that hold it, when only
    /// sources do.
    pub hint: Option<String>,
}

#[derive(serde::Serialize)]
pub struct Hold {
    /// The source, relative to the source root; `None` for the journal.
    pub path: Option<String>,
    pub code: String,
    pub reason: String,
}

#[cfg(test)]
pub(crate) fn test_engine() -> Engine {
    Engine::quiet(Config {
        device: DeviceConfig::default(),
        deadline: None,
        cancelled: Arc::new(AtomicBool::new(false)),
        artists: default_artist_settings,
    })
}
/// The artist settings of a test run: the defaults.
#[cfg(test)]
pub(crate) fn default_artist_settings() -> Result<ArtistSettings> {
    Ok(ArtistSettings::default())
}
/// A test engine whose USB connections go to `socket`, where nothing
/// listens: a run that reaches for the phone fails there, whatever phone is
/// attached to the machine.
#[cfg(test)]
pub(crate) fn offline_test_engine(socket: &Path) -> Engine {
    Engine::quiet(Config {
        device: DeviceConfig::new(None, Some(socket.as_os_str().to_owned())).unwrap(),
        deadline: None,
        cancelled: Arc::new(AtomicBool::new(false)),
        artists: default_artist_settings,
    })
}
#[cfg(test)]
mod tests;

pub(crate) mod execution;

pub(crate) mod recovery;
