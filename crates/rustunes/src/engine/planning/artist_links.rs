//! Linking album artists to Apple Music: the Apple Music artist ID each
//! album artist gets, sent with its new songs as `store_info.artist_id` so
//! the phone shows that artist's own picture (docs/02 §9.3, docs/07 §9.6).
//!
//! Only songs that reach the phone as M4A take part: ALAC and AAC `.m4a`
//! files, and FLACs sent as ALAC. An album artist's ID comes, in this order,
//! from the user's own setting, from an `atID` tag in its `.m4a` files, from
//! an earlier lookup, or from a new lookup on Apple Music. A lookup keeps an
//! ID only when an artist of exactly the album artist's name lists one of
//! the user's songs (same title, nearly the same length); anything less
//! sends nothing, and the phone goes on matching the name itself.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Result;
use serde::Serialize;

pub(crate) mod apple_music;
pub(crate) mod cache;
pub(crate) mod matching;

pub(crate) use music_protocol::media::artist_id::AppleMusicArtistId;

pub(crate) use apple_music::country;
pub(crate) use matching::fold;

use apple_music::{Failure, SearchApi};
use cache::{Cache, Entry};
use matching::LibrarySong;

/// Songs of one artist a lookup searches with, at most.
const SONGS_PER_ARTIST: usize = 3;

/// An album artist set by hand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Override {
    Id(AppleMusicArtistId),
    /// Never send an ID for this artist.
    None,
}

/// The hand-set entry for `name`, matched as lookups match names.
pub(crate) fn find<'a>(
    overrides: &'a [(String, Override)],
    name: &str,
) -> Option<&'a (String, Override)> {
    let name = fold(name);
    overrides.iter().find(|(key, _)| fold(key) == name)
}

/// The `atID` atom state read from a source file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileTag {
    /// Readable `.m4a` with no `atID` atom (or a non-`.m4a` file).
    Absent,
    /// A valid `atID` atom.
    Id(AppleMusicArtistId),
    /// An `atID` atom holding `0`, or a file whose `atID` could not be read:
    /// no valid ID, and left untouched by tag writes.
    Unwritable,
}

impl FileTag {
    pub(crate) fn id(self) -> Option<AppleMusicArtistId> {
        match self {
            Self::Id(id) => Some(id),
            Self::Absent | Self::Unwritable => None,
        }
    }
}

/// One song in scope.
#[derive(Clone, Debug)]
pub(crate) struct SongFile {
    /// Relative to the source root.
    pub(crate) relative_path: String,
    pub(crate) path: PathBuf,
    pub(crate) song: LibrarySong,
    /// The file's own `atID` state, for an `.m4a` file.
    pub(crate) tag: FileTag,
    /// An `.m4a` file, which can take an `atID`; a FLAC cannot.
    pub(crate) m4a: bool,
}

/// An album artist and its songs in scope.
#[derive(Clone, Debug)]
pub(crate) struct ArtistSongs {
    pub(crate) album_artist: String,
    pub(crate) songs: Vec<SongFile>,
}

/// Where an ID came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FoundBy {
    /// `rustunes config artist-link`.
    Setting,
    /// The `atID` tag of the artist's `.m4a` files.
    Tag,
    /// An earlier lookup.
    Saved,
    /// A lookup in this run.
    AppleMusic,
}

/// What became of one album artist.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub(crate) enum Outcome {
    Linked {
        apple_music_artist_id: AppleMusicArtistId,
        from: FoundBy,
    },
    /// Set to `none` by hand.
    Never,
    NotFound,
    /// Songs point at more than one artist ID.
    Unclear {
        apple_music_artist_ids: Vec<AppleMusicArtistId>,
    },
    /// Not looked up: the lookups stopped (see [`Resolution::failure`]).
    NotLookedUp,
}

/// Every album artist's outcome, by name as the songs spell it.
#[derive(Debug, Default)]
pub(crate) struct Resolution {
    pub(crate) artists: BTreeMap<String, Outcome>,
    /// The album artists whose ID a lookup found, in this run or an earlier
    /// one, including a tag that repeats it: only these IDs go into files.
    pub(crate) found_by_lookup: BTreeSet<String>,
    /// Why the lookups stopped early, if they did.
    pub(crate) failure: Option<String>,
    /// Requests sent to Apple.
    pub(crate) requests: usize,
}

impl Resolution {
    /// Record `name`'s outcome.
    fn settle(&mut self, name: &str, outcome: Outcome) {
        if matches!(
            outcome,
            Outcome::Linked {
                from: FoundBy::AppleMusic | FoundBy::Saved,
                ..
            }
        ) {
            self.found_by_lookup.insert(name.to_owned());
        }
        self.artists.insert(name.to_owned(), outcome);
    }

    /// Record `outcome` for every spelling in `names`.
    fn settle_all(&mut self, names: &[&str], outcome: Outcome) {
        for &spelling in names {
            self.settle(spelling, outcome.clone());
        }
    }

    /// Mark every spelling in `names` as confirmed by a lookup.
    fn mark_found_by_lookup(&mut self, names: &[&str]) {
        for &spelling in names {
            self.found_by_lookup.insert(spelling.to_owned());
        }
    }

    /// The ID to send for each album artist that has one.
    pub(crate) fn ids(&self) -> BTreeMap<String, AppleMusicArtistId> {
        self.artists
            .iter()
            .filter_map(|(name, outcome)| match outcome {
                Outcome::Linked {
                    apple_music_artist_id,
                    ..
                } => Some((name.clone(), *apple_music_artist_id)),
                _ => None,
            })
            .collect()
    }
}

/// What the lookup tells its caller as it goes.
#[derive(Debug)]
pub(crate) enum Step<'a> {
    /// `artists` need a lookup, which takes about `estimate` at Apple's pace.
    Starting { artists: usize, estimate: Duration },
    /// Artist `done` of `total` is being looked up.
    LookingUp {
        done: usize,
        total: usize,
        artist: &'a str,
    },
    /// Another run is looking artists up; this one waits for it to finish.
    Waiting,
    /// Taking the lookup lock observed a newly damaged or unreadable cache file.
    CacheTrouble(&'a cache::Trouble),
    /// Apple refused a request; the next try waits `wait`.
    SlowingDown { wait: Duration },
    /// The lookups of all `total` artists are over.
    Finished { total: usize },
}

/// How the lookups wait between requests: really, or not at all in tests.
pub(crate) trait Pace {
    /// Note that a request is going out now, without waiting, so the next
    /// wait measures from this moment.
    fn mark(&mut self) {}
    /// Wait until `duration` has passed since the last mark or wait ended,
    /// when the request before this one went out.
    fn wait(&mut self, duration: Duration);
}

/// Real time: Apple's pace between requests. The time Apple takes to answer
/// counts toward the pause, so requests go out every 3.3 s, not every 3.3 s
/// plus the answer's time.
#[derive(Default)]
pub(crate) struct Clock {
    last: Option<std::time::Instant>,
}

impl Pace for Clock {
    fn mark(&mut self) {
        self.last = Some(std::time::Instant::now());
    }

    fn wait(&mut self, duration: Duration) {
        let passed = self.last.map_or(Duration::ZERO, |last| last.elapsed());
        std::thread::sleep(duration.saturating_sub(passed));
        self.last = Some(std::time::Instant::now());
    }
}

/// Sends requests at Apple's pace, pausing once after a refusal.
struct Requests<'c> {
    api: &'c mut dyn SearchApi,
    pace: &'c mut dyn Pace,
    spacing: Duration,
    sent: usize,
}

impl Requests<'_> {
    fn send<T>(
        &mut self,
        report: &mut dyn FnMut(Step<'_>) -> Result<()>,
        mut request: impl FnMut(&mut dyn SearchApi) -> Result<T, Failure>,
    ) -> Result<Result<T, Failure>> {
        for attempt in 0..2 {
            if self.sent > 0 && attempt == 0 {
                self.pace.wait(self.spacing);
            } else if self.sent == 0 {
                self.pace.mark();
            }
            self.sent += 1;
            match request(self.api) {
                Err(Failure::Refused(detail)) if attempt == 0 => {
                    tracing::info!(%detail, "Apple Music refused a lookup; waiting before one more try");
                    report(Step::SlowingDown {
                        wait: apple_music::BACK_OFF,
                    })?;
                    self.pace.wait(apple_music::BACK_OFF);
                }
                other => return Ok(other),
            }
        }
        unreachable!("the second attempt returns")
    }
}

/// Case/punctuation spellings of the same album artist coalesced into one
/// lookup group so duplicate lookups and split tag reads cannot happen.
struct FoldedArtist<'a> {
    canonical: &'a str,
    names: Vec<&'a str>,
    songs: Vec<&'a SongFile>,
}

fn coalesce(artists: &[ArtistSongs]) -> Vec<FoldedArtist<'_>> {
    let mut groups: Vec<FoldedArtist<'_>> = Vec::new();
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    for artist in artists {
        let key = fold(&artist.album_artist);
        let at = *index.entry(key).or_insert_with(|| {
            let at = groups.len();
            groups.push(FoldedArtist {
                canonical: artist.album_artist.as_str(),
                names: Vec::new(),
                songs: Vec::new(),
            });
            at
        });
        let entry = &mut groups[at];
        if !entry.names.contains(&artist.album_artist.as_str()) {
            entry.names.push(artist.album_artist.as_str());
        }
        entry.songs.extend(artist.songs.iter());
    }
    groups
}

/// The ID each album artist in `artists` gets. Lookups run only for the
/// artists no setting, tag or earlier lookup answers, with the cache's
/// lookup lock held; each answer is saved in `cache` as it comes, so an
/// interrupted run keeps what it found. A request that fails stops the
/// lookups for this run: the rest are `NotLookedUp`, and
/// [`Resolution::failure`] says why. Errors are only `report`'s (an
/// interrupted run) and the lock's.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve(
    artists: &[ArtistSongs],
    country: &str,
    overrides: &[(String, Override)],
    cache: &mut Cache,
    api: &mut dyn SearchApi,
    pace: &mut dyn Pace,
    now: u64,
    report: &mut dyn FnMut(Step<'_>) -> Result<()>,
) -> Result<Resolution> {
    let groups = coalesce(artists);
    let mut resolution = Resolution::default();
    let mut waiting = Vec::new();
    for group in &groups {
        let name = group.canonical;
        let outcome = if let Some((_, link)) = find(overrides, name) {
            Some(match link {
                Override::Id(id) => Outcome::Linked {
                    apple_music_artist_id: *id,
                    from: FoundBy::Setting,
                },
                Override::None => Outcome::Never,
            })
        } else if let Some(outcome) = tagged(name, &group.songs) {
            // A tag that repeats what a lookup found is that lookup's answer
            // too, so the artist's untagged files take it.
            if let Outcome::Linked {
                apple_music_artist_id,
                ..
            } = &outcome
                && matches!(
                    cache.get(country, name),
                    Some(Entry::Found { apple_music_artist_id: found, .. }) if found == apple_music_artist_id
                )
            {
                resolution.mark_found_by_lookup(&group.names);
            }
            Some(outcome)
        } else {
            saved(cache, country, name, now)
        };
        match outcome {
            Some(outcome) => resolution.settle_all(&group.names, outcome),
            None => waiting.push(group),
        }
    }
    if waiting.is_empty() && !cache.needs_damage_rotation() {
        return Ok(resolution);
    }
    // One run at a time asks Apple. Once this one may, it takes what a run
    // it waited for found.
    let trouble_before = cache.trouble.clone();
    let waited = cache.lock(&mut || report(Step::Waiting))?;
    if let Some(trouble) = &cache.trouble
        && cache.trouble != trouble_before
    {
        report(Step::CacheTrouble(trouble))?;
    }
    for group in &groups {
        if let Some(Outcome::Linked {
            apple_music_artist_id,
            from: FoundBy::Tag,
        }) = resolution.artists.get(group.canonical)
            && matches!(
                cache.get(country, group.canonical),
                Some(Entry::Found { apple_music_artist_id: found, .. }) if found == apple_music_artist_id
            )
        {
            resolution.mark_found_by_lookup(&group.names);
        }
    }
    let mut pending = Vec::new();
    for group in waiting {
        let name = group.canonical;
        match saved(cache, country, name, now) {
            Some(outcome) => resolution.settle_all(&group.names, outcome),
            None => pending.push(group),
        }
    }
    if pending.is_empty() {
        return Ok(resolution);
    }
    if waited {
        // That run's last request may have just gone out.
        pace.wait(apple_music::SPACING);
    }

    // About three requests per artist: the artist search, then the song
    // lists of its namesakes (at most three), or song searches followed by
    // an artist lookup when none lists one of its songs.
    let requests = pending.len() * 3;
    report(Step::Starting {
        artists: pending.len(),
        estimate: apple_music::SPACING * u32::try_from(requests).unwrap_or(u32::MAX),
    })?;
    let mut requests = Requests {
        api,
        pace,
        spacing: apple_music::SPACING,
        sent: 0,
    };
    let total = pending.len();
    for (done, group) in pending.iter().enumerate() {
        let name = group.canonical;
        if resolution.failure.is_some() {
            resolution.settle_all(&group.names, Outcome::NotLookedUp);
            continue;
        }
        report(Step::LookingUp {
            done,
            total,
            artist: name,
        })?;
        let outcome = match look_up(&mut requests, report, name, &group.songs, country)? {
            Ok(outcome) => outcome,
            Err(failure) => {
                tracing::warn!(artist = name, %failure, "Apple Music lookups stopped");
                resolution.failure = Some(failure.to_string());
                resolution.settle_all(&group.names, Outcome::NotLookedUp);
                continue;
            }
        };
        remember(cache, country, name, &outcome, now);
        resolution.settle_all(&group.names, outcome);
    }
    resolution.requests = requests.sent;
    report(Step::Finished { total })?;
    Ok(resolution)
}

/// At most this many namesakes have their song lists read.
const NAMESAKES: usize = 3;

/// Look `artist` up: first among Apple's artists of exactly its name, each
/// confirmed by one of the library's songs in that artist's own song list
/// (title and length); failing that, by searching for up to
/// [`SONGS_PER_ARTIST`] of its songs, credited to it first, and confirming
/// every candidate ID's own name with one artist lookup. Apple's search for
/// songs misses many of an artist's songs that its song list holds, and
/// lists a joint song under the first performer's ID.
fn look_up(
    requests: &mut Requests<'_>,
    report: &mut dyn FnMut(Step<'_>) -> Result<()>,
    name: &str,
    song_files: &[&SongFile],
    country: &str,
) -> Result<Result<Outcome, Failure>> {
    let songs: Vec<LibrarySong> = song_files.iter().map(|s| s.song.clone()).collect();
    let named = match requests.send(report, |c| c.find_artists(name, country))? {
        Ok(named) => named,
        Err(failure) => return Ok(Err(failure)),
    };
    let mut namesakes = Vec::new();
    for found in &named {
        if let Some(id) = found.artist_id
            && found.wrapper_type.as_deref() == Some("artist")
            && fold(&found.artist_name) == fold(name)
            && !namesakes.contains(&id)
        {
            namesakes.push(id);
        }
    }
    let mut supported = BTreeSet::new();
    for &id in namesakes.iter().take(NAMESAKES) {
        match requests.send(report, |c| c.artist_songs(id, country))? {
            Ok(listed) => {
                if listed
                    .iter()
                    .any(|s| songs.iter().any(|l| matching::same_recording(s, l)))
                {
                    supported.insert(id);
                }
            }
            Err(failure) => return Ok(Err(failure)),
        }
    }
    match supported.len() {
        0 => {}
        1 => {
            return Ok(Ok(Outcome::Linked {
                apple_music_artist_id: *supported.first().expect("one"),
                from: FoundBy::AppleMusic,
            }));
        }
        _ => {
            return Ok(Ok(Outcome::Unclear {
                apple_music_artist_ids: supported.into_iter().collect(),
            }));
        }
    }
    let mut checked = BTreeSet::new();
    let mut confirmed = BTreeSet::new();
    for song in matching::pick(&songs, name, SONGS_PER_ARTIST) {
        let term = matching::search_term(song, name);
        let results = match requests.send(report, |c| c.search(&term, country))? {
            Ok(results) => results,
            Err(failure) => return Ok(Err(failure)),
        };
        let ids: Vec<AppleMusicArtistId> = results
            .iter()
            .filter(|r| matching::supports(r, song, name))
            .filter_map(|r| r.artist_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|id| checked.insert(*id))
            .collect();
        if ids.is_empty() {
            continue;
        }
        // A song lists its performers' joint name under the first performer's
        // ID, and prefix-sharing names (such as tribute acts) pass
        // `credited_first`; confirm every candidate ID's own name before
        // deciding.
        let artists = match requests.send(report, |c| c.artists(&ids, country))? {
            Ok(artists) => artists,
            Err(failure) => return Ok(Err(failure)),
        };
        confirmed.extend(artists.iter().filter_map(|a| {
            let id = a.artist_id?;
            (a.wrapper_type.as_deref() == Some("artist")
                && ids.contains(&id)
                && fold(&a.artist_name) == fold(name))
            .then_some(id)
        }));
        if !confirmed.is_empty() {
            break;
        }
        tracing::info!(
            artist = name,
            ids = ?ids.iter().map(|id| id.get()).collect::<Vec<_>>(),
            "the matching songs' artist has another name"
        );
    }
    Ok(Ok(match confirmed.len() {
        0 => Outcome::NotFound,
        1 => Outcome::Linked {
            apple_music_artist_id: *confirmed.first().expect("one"),
            from: FoundBy::AppleMusic,
        },
        _ => Outcome::Unclear {
            apple_music_artist_ids: confirmed.into_iter().collect(),
        },
    }))
}

/// The ID the artist's own `.m4a` files carry: from the songs whose own
/// artist is the album artist (an `atID` names the song's artist), when they
/// agree.
fn tagged(album_artist: &str, songs: &[&SongFile]) -> Option<Outcome> {
    let name = fold(album_artist);
    let ids: BTreeSet<AppleMusicArtistId> = songs
        .iter()
        .filter(|s| fold(&s.song.artist) == name)
        .filter_map(|s| s.tag.id())
        .collect();
    match ids.len() {
        0 => None,
        1 => Some(Outcome::Linked {
            apple_music_artist_id: *ids.first().expect("one"),
            from: FoundBy::Tag,
        }),
        _ => Some(Outcome::Unclear {
            apple_music_artist_ids: ids.into_iter().collect(),
        }),
    }
}

/// An earlier lookup's answer that still stands.
fn saved(cache: &Cache, country: &str, name: &str, now: u64) -> Option<Outcome> {
    cache
        .get(country, name)
        .filter(|entry| entry.current(now))
        .map(|entry| match entry {
            Entry::Found {
                apple_music_artist_id,
                ..
            } => Outcome::Linked {
                apple_music_artist_id: *apple_music_artist_id,
                from: FoundBy::Saved,
            },
            Entry::NotFound { .. } => Outcome::NotFound,
            Entry::Unclear {
                apple_music_artist_ids,
                ..
            } => Outcome::Unclear {
                apple_music_artist_ids: apple_music_artist_ids.clone(),
            },
        })
}

/// Keep `outcome` in the cache, saved at once: an interrupted run loses
/// nothing it found. A save that fails is logged; the run goes on.
fn remember(cache: &mut Cache, country: &str, name: &str, outcome: &Outcome, now: u64) {
    let name = name.to_owned();
    let entry = match outcome {
        Outcome::Linked {
            apple_music_artist_id,
            ..
        } => Entry::Found {
            name,
            apple_music_artist_id: *apple_music_artist_id,
            checked: now,
        },
        Outcome::NotFound => Entry::NotFound { name, checked: now },
        Outcome::Unclear {
            apple_music_artist_ids,
        } => Entry::Unclear {
            name,
            apple_music_artist_ids: apple_music_artist_ids.clone(),
            checked: now,
        },
        Outcome::Never | Outcome::NotLookedUp => return,
    };
    cache.put(country, entry);
    if let Err(error) = cache.save() {
        tracing::warn!(error = %format!("{error:#}"), "artist lookup not kept");
    }
}

/// A source that takes part: it reaches the phone as M4A, is not part of a
/// compilation, and has an album artist (its artist when the tag is empty,
/// as the phone groups it).
#[derive(Clone, Debug)]
pub(crate) struct Linkable {
    pub(crate) album_artist: String,
    pub(crate) song: LibrarySong,
    /// An `.m4a` file, which can carry an `atID`.
    pub(crate) m4a: bool,
}

fn linkable(
    title: &str,
    artist: &str,
    album_artist: Option<&str>,
    compilation: Option<bool>,
    duration_ms: u64,
    m4a: bool,
) -> Option<Linkable> {
    let album_artist = album_artist
        .filter(|a| !a.trim().is_empty())
        .unwrap_or(artist);
    (compilation != Some(true) && !fold(album_artist).is_empty()).then(|| Linkable {
        album_artist: album_artist.to_owned(),
        song: LibrarySong {
            title: title.to_owned(),
            artist: artist.to_owned(),
            duration_ms,
        },
        m4a,
    })
}

/// An ALAC `.m4a` source that fits the insertion profile.
pub(crate) fn alac_linkable(
    metadata: &music_protocol::media::metadata::Metadata,
    file_bytes: u64,
) -> Option<Linkable> {
    if file_bytes == 0 || file_bytes > music_protocol::protocol::transfer::MAX_AUDIO {
        return None;
    }
    if !super::source_validation::alac_metadata_supported(metadata) {
        return None;
    }
    let scalar = metadata.projected().ok()?;
    let timing = &metadata.timing;
    let duration_ms = timing
        .duration_ticks
        .checked_mul(1000)?
        .checked_div(u64::from(timing.timescale))?;
    linkable(
        scalar.title,
        scalar.artist,
        scalar.album_artist,
        scalar.compilation,
        duration_ms,
        true,
    )
}

/// Any other source: an AAC `.m4a`, or a FLAC sent as ALAC (`convert_flac`),
/// that fits the insert-batch profile. MP3s and FLACs sent as FLAC never take
/// part (the user's choice; the phone itself would take an ID for any format).
pub(crate) fn other_linkable(
    source: &music_protocol::media::mpeg::Source,
    relative_path: &str,
    convert_flac: bool,
) -> Option<Linkable> {
    use music_protocol::media::format::Format;
    let m4a = Path::new(relative_path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("m4a"));
    let format = source.format();
    let aac = matches!(
        format,
        Format::AacLc | Format::HeAac | Format::HeAacV2 | Format::Usac
    ) && m4a;
    let flac = convert_flac
        && format == Format::Flac
        && crate::engine::execution::flac_to_alac::convertible(source).is_ok();
    if !aac && !flac {
        return None;
    }
    if source.fingerprint.file_bytes == 0 {
        return None;
    }
    let assessment = super::source_collection::mp3::preparation::assess(source);
    if assessment.batch_refusals().next().is_some() || assessment.coded_timing_proposal.is_none() {
        return None;
    }
    let stream = source.stream.as_ref()?;
    let duration_ms = stream
        .valid_samples
        .checked_mul(1000)?
        .checked_div(u64::from(stream.encoded.sample_rate))?;
    let metadata = assessment.metadata.as_ref()?;
    linkable(
        &metadata.title,
        &metadata.artist,
        metadata.album_artist.as_deref(),
        metadata.compilation,
        duration_ms,
        m4a,
    )
}

/// The ID a source's insert carries: its album artist's, when it takes part.
pub(crate) fn apple_music_artist_id(
    ids: &BTreeMap<String, AppleMusicArtistId>,
    linkable: Option<Linkable>,
) -> Option<AppleMusicArtistId> {
    ids.get(&linkable?.album_artist).copied()
}

/// The sources in scope, grouped by album artist, with each `.m4a` file's
/// own `atID` read. Locally duplicate-audio files (skipped by the planner as
/// `duplicate_source_audio`) are excluded. An `atID` that is `0` or cannot be
/// read provides no ID and is left untouched by tag writes.
pub(crate) fn songs(
    sources: &super::source_collection::SourceCollection,
    convert_flac: bool,
) -> Vec<ArtistSongs> {
    let mut alac_audio_counts: BTreeMap<[u8; 32], usize> = BTreeMap::new();
    for track in &sources.tracks {
        *alac_audio_counts
            .entry(track.fingerprint.audio.sha256)
            .or_default() += 1;
    }
    let mut other_by_sha: BTreeMap<&str, Vec<&music_protocol::media::mpeg::EncodedMpeg>> =
        BTreeMap::new();
    for track in &sources.mp3_tracks {
        other_by_sha
            .entry(track.source.fingerprint.audio.sha256.as_str())
            .or_default()
            .push(&track.source.fingerprint.audio);
    }
    let mut groups: BTreeMap<String, Vec<SongFile>> = BTreeMap::new();
    let alac = sources.tracks.iter().filter_map(|t| {
        if alac_audio_counts[&t.fingerprint.audio.sha256] > 1 {
            return None;
        }
        let linkable = alac_linkable(&t.metadata, t.fingerprint.file_bytes)?;
        let path = sources.base_directory.join(&t.relative_path);
        if super::source_reads::artwork(&path).is_err() {
            return None;
        }
        Some((t.relative_path.as_str(), linkable))
    });
    let other = sources.mp3_tracks.iter().filter_map(|t| {
        let duplicate = other_by_sha[t.source.fingerprint.audio.sha256.as_str()]
            .iter()
            .filter(|&&audio| *audio == t.source.fingerprint.audio)
            .count()
            > 1;
        if duplicate {
            return None;
        }
        other_linkable(&t.source, &t.relative_path, convert_flac)
            .map(|l| (t.relative_path.as_str(), l))
    });
    for (relative_path, linkable) in alac.chain(other) {
        let path = sources.base_directory.join(relative_path);
        let tag = if linkable.m4a {
            match music_protocol::media::artist_id::read_tag(&path) {
                Ok(music_protocol::media::artist_id::Tag::Absent) => FileTag::Absent,
                Ok(music_protocol::media::artist_id::Tag::Id(id)) => FileTag::Id(id),
                Ok(music_protocol::media::artist_id::Tag::Zero) => {
                    tracing::info!(path = relative_path, "artist ID tag is 0");
                    FileTag::Unwritable
                }
                Err(error) => {
                    tracing::info!(path = relative_path, error = %format!("{error:#}"), "artist ID tag not read");
                    FileTag::Unwritable
                }
            }
        } else {
            FileTag::Absent
        };
        groups
            .entry(linkable.album_artist)
            .or_default()
            .push(SongFile {
                relative_path: relative_path.to_owned(),
                path,
                song: linkable.song,
                tag,
                m4a: linkable.m4a,
            });
    }
    groups
        .into_iter()
        .map(|(album_artist, songs)| ArtistSongs {
            album_artist,
            songs,
        })
        .collect()
}

/// The songs whose `.m4a` file should take the album artist's ID as its
/// `atID`: IDs found by a lookup (this run's or an earlier one's, or a tag
/// that repeats one), files without one, and songs whose own artist is the
/// album artist.
pub(crate) fn tags_to_write<'a>(
    artists: &'a [ArtistSongs],
    resolution: &Resolution,
) -> Vec<(&'a SongFile, AppleMusicArtistId)> {
    artists
        .iter()
        .filter(|artist| resolution.found_by_lookup.contains(&artist.album_artist))
        .filter_map(
            |artist| match resolution.artists.get(&artist.album_artist) {
                Some(Outcome::Linked {
                    apple_music_artist_id,
                    ..
                }) => Some((artist, *apple_music_artist_id)),
                _ => None,
            },
        )
        .flat_map(|(artist, id)| {
            let name = fold(&artist.album_artist);
            artist
                .songs
                .iter()
                .filter(move |s| s.m4a && s.tag == FileTag::Absent && fold(&s.song.artist) == name)
                .map(move |s| (s, id))
        })
        .collect()
}

#[cfg(test)]
mod tests;
