//! Lookups against a scripted catalogue: no network.
use super::apple_music::{Artist, Song};
use super::*;

fn id(n: u64) -> AppleMusicArtistId {
    AppleMusicArtistId::new(n).unwrap()
}

/// Answers searches by term and lookups by ID; records every request.
#[derive(Default)]
struct Scripted {
    songs: BTreeMap<String, Vec<Song>>,
    artists: BTreeMap<u64, &'static str>,
    /// Artist searches by name.
    named: BTreeMap<String, Vec<u64>>,
    /// Each artist's song list.
    listed: BTreeMap<u64, Vec<Song>>,
    /// Refuse the requests with these numbers (1-based).
    refuse: BTreeSet<usize>,
    unreachable: bool,
    requests: Vec<String>,
}

impl SearchApi for Scripted {
    fn search(&mut self, term: &str, country: &str) -> Result<Vec<Song>, Failure> {
        self.requests.push(format!("search {term} ({country})"));
        if self.unreachable {
            return Err(Failure::Unreachable("no network".into()));
        }
        if self.refuse.contains(&self.requests.len()) {
            return Err(Failure::Refused("HTTP 403".into()));
        }
        Ok(self.songs.get(term).cloned().unwrap_or_default())
    }

    fn artists(
        &mut self,
        ids: &[AppleMusicArtistId],
        country: &str,
    ) -> Result<Vec<Artist>, Failure> {
        let raw: Vec<u64> = ids.iter().map(|id| id.get()).collect();
        self.requests.push(format!("lookup {raw:?} ({country})"));
        if self.refuse.contains(&self.requests.len()) {
            return Err(Failure::Refused("HTTP 503".into()));
        }
        Ok(ids
            .iter()
            .filter_map(|id| {
                self.artists.get(&id.get()).map(|name| Artist {
                    wrapper_type: Some("artist".into()),
                    artist_id: Some(*id),
                    artist_name: (*name).into(),
                })
            })
            .collect())
    }

    fn find_artists(&mut self, name: &str, country: &str) -> Result<Vec<Artist>, Failure> {
        self.requests
            .push(format!("artists named {name} ({country})"));
        if self.unreachable {
            return Err(Failure::Unreachable("no network".into()));
        }
        if self.refuse.contains(&self.requests.len()) {
            return Err(Failure::Refused("HTTP 403".into()));
        }
        Ok(self
            .named
            .get(name)
            .into_iter()
            .flatten()
            .map(|n| Artist {
                wrapper_type: Some("artist".into()),
                artist_id: AppleMusicArtistId::new(*n),
                artist_name: self.artists.get(n).copied().unwrap_or(name).into(),
            })
            .collect())
    }

    fn artist_songs(
        &mut self,
        id: AppleMusicArtistId,
        country: &str,
    ) -> Result<Vec<Song>, Failure> {
        self.requests.push(format!("songs of {id} ({country})"));
        if self.refuse.contains(&self.requests.len()) {
            return Err(Failure::Refused("HTTP 403".into()));
        }
        Ok(self.listed.get(&id.get()).cloned().unwrap_or_default())
    }
}

#[derive(Default)]
struct Waits {
    waits: Vec<Duration>,
    marks: usize,
}

impl Pace for Waits {
    fn mark(&mut self) {
        self.marks += 1;
    }

    fn wait(&mut self, duration: Duration) {
        self.waits.push(duration);
    }
}

fn song(n: u64, artist: &str, title: &str, ms: u64) -> Song {
    Song {
        wrapper_type: Some("track".into()),
        kind: Some("song".into()),
        artist_id: AppleMusicArtistId::new(n),
        artist_name: artist.into(),
        track_name: title.into(),
        track_time_ms: Some(ms),
    }
}

fn file(artist: &str, title: &str, ms: u64, tag: Option<u64>) -> SongFile {
    SongFile {
        relative_path: format!("{title}.m4a"),
        path: PathBuf::from(format!("/music/{title}.m4a")),
        song: LibrarySong {
            title: title.into(),
            artist: artist.into(),
            duration_ms: ms,
        },
        tag: tag
            .and_then(AppleMusicArtistId::new)
            .map_or(FileTag::Absent, FileTag::Id),
        m4a: true,
    }
}

fn artist(name: &str, songs: Vec<SongFile>) -> ArtistSongs {
    ArtistSongs {
        album_artist: name.into(),
        songs,
    }
}

const NOW: u64 = 2_000_000_000;

fn run(
    artists: &[ArtistSongs],
    overrides: &[(String, Override)],
    cache: &mut Cache,
    catalogue: &mut Scripted,
) -> (Resolution, Vec<String>, Waits) {
    let mut steps = Vec::new();
    let mut waits = Waits::default();
    let resolution = resolve(
        artists,
        "de",
        overrides,
        cache,
        catalogue,
        &mut waits,
        NOW,
        &mut |step| {
            steps.push(format!("{step:?}"));
            Ok(())
        },
    )
    .unwrap();
    (resolution, steps, waits)
}

#[test]
fn an_artist_is_linked_when_its_namesake_lists_one_of_the_songs() {
    let mut catalogue = Scripted::default();
    // Apple lists The Lanterns under its exact name, with another artist of
    // a similar name; only the first has the song, at nearly its length.
    catalogue.named.insert("The Lanterns".into(), vec![99, 11]);
    catalogue.artists.insert(99, "Lanterns");
    catalogue.artists.insert(11, "The Lanterns");
    catalogue.listed.insert(
        11,
        vec![
            song(11, "The Lanterns", "Other Song", 100_000),
            song(11, "The Lanterns", "Paper Boats (Remastered)", 201_000),
        ],
    );
    // Two artists named Hollow Marsh; only one lists the song.
    catalogue.named.insert("Hollow Marsh".into(), vec![31, 32]);
    catalogue
        .listed
        .insert(31, vec![song(31, "Hollow Marsh", "Two", 300_000)]);
    catalogue
        .listed
        .insert(32, vec![song(32, "Hollow Marsh", "Two", 100_500)]);
    let artists = [
        artist(
            "The Lanterns",
            vec![file("The Lanterns", "Paper Boats", 200_000, None)],
        ),
        artist(
            "Hollow Marsh",
            vec![file("Hollow Marsh", "Two", 100_000, None)],
        ),
        artist(
            "Unknown Band",
            vec![file("Unknown Band", "Nowhere", 100_000, None)],
        ),
    ];
    let mut cache = Cache::in_memory();
    let (resolution, steps, waits) = run(&artists, &[], &mut cache, &mut catalogue);
    let linked = |n| Outcome::Linked {
        apple_music_artist_id: id(n),
        from: FoundBy::AppleMusic,
    };
    assert_eq!(resolution.artists["The Lanterns"], linked(11));
    assert_eq!(resolution.artists["Hollow Marsh"], linked(32));
    assert_eq!(resolution.artists["Unknown Band"], Outcome::NotFound);
    assert_eq!(resolution.failure, None);
    assert_eq!(
        catalogue.requests,
        [
            "artists named The Lanterns (de)",
            "songs of 11 (de)",
            "artists named Hollow Marsh (de)",
            "songs of 31 (de)",
            "songs of 32 (de)",
            "artists named Unknown Band (de)",
            "search Unknown Band Nowhere (de)",
        ]
    );
    // Spaced at Apple's pace, with the time it takes said first.
    assert_eq!(resolution.requests, 7);
    assert_eq!(waits.marks, 1);
    assert_eq!(waits.waits, vec![apple_music::SPACING; 6]);
    // Three requests an artist: 9 × 3.3 s = 29.7 s.
    assert!(
        steps[0].starts_with("Starting { artists: 3, estimate: 29.7s }"),
        "{steps:?}"
    );
    assert_eq!(
        resolution.ids(),
        BTreeMap::from([
            ("Hollow Marsh".into(), id(32)),
            ("The Lanterns".into(), id(11))
        ])
    );

    // The answers are kept: a second run sends nothing.
    let mut quiet = Scripted::default();
    let (again, steps, _) = run(&artists, &[], &mut cache, &mut quiet);
    assert!(quiet.requests.is_empty() && steps.is_empty());
    assert_eq!(
        again.artists["The Lanterns"],
        Outcome::Linked {
            apple_music_artist_id: id(11),
            from: FoundBy::Saved
        }
    );
    assert_eq!(again.artists["Unknown Band"], Outcome::NotFound);
}

#[test]
fn a_song_search_takes_a_joint_credit_but_the_ids_own_name_must_be_the_album_artist() {
    let mut catalogue = Scripted::default();
    // Neither is in the artist search. The duo's song is listed under its
    // first member's ID; the star's duet under the star's own.
    catalogue.songs.insert(
        "Some Duo Harbour".into(),
        vec![song(21, "Some Duo", "Harbour", 180_000)],
    );
    catalogue.artists.insert(21, "Some");
    catalogue.songs.insert(
        "Solo Star Low Tide".into(),
        vec![
            song(41, "Solo Star & Guest", "Low Tide", 214_000),
            // Another artist whose name merely starts the same way.
            song(42, "Solo Starling", "Low Tide", 214_000),
        ],
    );
    catalogue.artists.insert(41, "Solo Star");
    let artists = [
        artist("Some Duo", vec![file("Some Duo", "Harbour", 180_000, None)]),
        artist(
            "Solo Star",
            vec![file("Solo Star, Guest", "Low Tide", 214_250, None)],
        ),
    ];
    let (resolution, _, _) = run(&artists, &[], &mut Cache::in_memory(), &mut catalogue);
    assert_eq!(resolution.artists["Some Duo"], Outcome::NotFound);
    assert_eq!(
        resolution.artists["Solo Star"],
        Outcome::Linked {
            apple_music_artist_id: id(41),
            from: FoundBy::AppleMusic
        }
    );
    assert_eq!(
        catalogue.requests,
        [
            "artists named Some Duo (de)",
            "search Some Duo Harbour (de)",
            "lookup [21] (de)",
            "artists named Solo Star (de)",
            "search Solo Star Low Tide (de)",
            "lookup [41] (de)",
        ]
    );
}

#[test]
fn settings_and_tags_come_before_any_lookup() {
    let artists = [
        artist(
            "Set By Hand",
            vec![file("Set By Hand", "One", 1000, Some(5))],
        ),
        artist("Never Me", vec![file("Never Me", "Two", 1000, None)]),
        artist(
            "Tagged",
            vec![
                file("Tagged", "Three", 1000, Some(7)),
                // A guest song's tag names the guest's ID: not used.
                file("Tagged feat. Guest", "Four", 1000, Some(8)),
                file("Tagged", "Five", 1000, None),
            ],
        ),
        artist(
            "Two Tags",
            vec![
                file("Two Tags", "Six", 1000, Some(1)),
                file("Two Tags", "Seven", 1000, Some(2)),
            ],
        ),
    ];
    let overrides = [
        ("set by hand".into(), Override::Id(id(42))),
        ("Never Me".into(), Override::None),
    ];
    let mut catalogue = Scripted::default();
    let (resolution, _, _) = run(
        &artists,
        &overrides,
        &mut Cache::in_memory(),
        &mut catalogue,
    );
    assert!(catalogue.requests.is_empty());
    assert_eq!(
        resolution.artists["Set By Hand"],
        Outcome::Linked {
            apple_music_artist_id: id(42),
            from: FoundBy::Setting
        }
    );
    assert_eq!(resolution.artists["Never Me"], Outcome::Never);
    assert_eq!(
        resolution.artists["Tagged"],
        Outcome::Linked {
            apple_music_artist_id: id(7),
            from: FoundBy::Tag
        }
    );
    assert_eq!(
        resolution.artists["Two Tags"],
        Outcome::Unclear {
            apple_music_artist_ids: vec![id(1), id(2)]
        }
    );
    // Only looked-up IDs are written into files.
    assert!(tags_to_write(&artists, &resolution).is_empty());

    // A tag that repeats an ID a lookup found goes into the artist's own
    // untagged songs too; one that differs from it goes nowhere.
    for (found, written) in [(7, vec![("Five", 7)]), (9, vec![])] {
        let mut cache = Cache::in_memory();
        cache.put(
            "de",
            Entry::Found {
                name: "Tagged".into(),
                apple_music_artist_id: id(found),
                checked: NOW,
            },
        );
        let (resolution, _, _) = run(&artists, &overrides, &mut cache, &mut catalogue);
        assert!(catalogue.requests.is_empty());
        assert_eq!(
            resolution.artists["Tagged"],
            Outcome::Linked {
                apple_music_artist_id: id(7),
                from: FoundBy::Tag
            }
        );
        let writes: Vec<_> = tags_to_write(&artists, &resolution)
            .into_iter()
            .map(|(s, id)| (s.song.title.as_str(), id.get()))
            .collect();
        assert_eq!(writes, written, "{found}");
    }
}

#[test]
fn going_back_to_the_lookup_looks_the_artist_up_again_unless_a_tag_names_one() {
    // A lookup linked the wrong namesake, and the artist's songs are FLACs,
    // so only the cache holds it.
    let mut flac = file("The Lanterns", "Paper Boats", 200_000, None);
    flac.m4a = false;
    let artists = [artist("The Lanterns", vec![flac])];
    let mut cache = Cache::in_memory();
    for country in ["de", "us"] {
        cache.put(
            country,
            Entry::Found {
                name: "The Lanterns".into(),
                apple_music_artist_id: id(99),
                checked: NOW - 1,
            },
        );
    }
    let mut catalogue = Scripted::default();
    catalogue.named.insert("The Lanterns".into(), vec![11]);
    catalogue
        .listed
        .insert(11, vec![song(11, "The Lanterns", "Paper Boats", 200_000)]);
    let (before, _, _) = run(&artists, &[], &mut cache, &mut catalogue);
    assert_eq!(before.ids()["The Lanterns"], id(99));
    assert!(catalogue.requests.is_empty());
    // `config artist-link "The Lanterns" auto` drops it in every country.
    assert!(cache.forget("the lanterns"));
    assert!(cache.get("us", "The Lanterns").is_none());
    assert!(!cache.forget("The Lanterns"));
    let (after, _, _) = run(&artists, &[], &mut cache, &mut catalogue);
    assert_eq!(
        after.artists["The Lanterns"],
        Outcome::Linked {
            apple_music_artist_id: id(11),
            from: FoundBy::AppleMusic
        }
    );
    assert_eq!(catalogue.requests[0], "artists named The Lanterns (de)");
    // An `atID` in the artist's own .m4a songs still comes first.
    let tagged = [artist(
        "The Lanterns",
        vec![file("The Lanterns", "Paper Boats", 200_000, Some(99))],
    )];
    cache.forget("The Lanterns");
    let mut quiet = Scripted::default();
    let (tag, _, _) = run(&tagged, &[], &mut cache, &mut quiet);
    assert_eq!(tag.ids()["The Lanterns"], id(99));
    assert!(quiet.requests.is_empty());
}

#[test]
fn two_artists_behind_one_name_are_unclear_and_up_to_three_songs_are_tried() {
    let mut catalogue = Scripted::default();
    catalogue.songs.insert(
        "Hollow Marsh Two".into(),
        vec![
            song(31, "Hollow Marsh", "Two", 100_000),
            song(32, "Hollow Marsh", "Two", 101_000),
        ],
    );
    catalogue.artists.insert(31, "Hollow Marsh");
    catalogue.artists.insert(32, "Hollow Marsh");
    catalogue.songs.insert(
        "Quiet Four".into(),
        vec![song(41, "Quiet", "Four", 100_000)],
    );
    catalogue.artists.insert(41, "Quiet");
    let artists = [
        artist(
            "Hollow Marsh",
            vec![file("Hollow Marsh", "Two", 100_000, None)],
        ),
        artist(
            "Quiet",
            vec![
                file("Quiet", "One", 100_000, None),
                file("Quiet", "Two", 100_000, None),
                file("Quiet", "Three", 100_000, None),
                file("Quiet", "Four", 100_000, None),
            ],
        ),
    ];
    // Two namesakes that both list the song are unclear too.
    catalogue.named.insert("Twins".into(), vec![51, 52]);
    for id in [51, 52] {
        catalogue
            .listed
            .insert(id, vec![song(id, "Twins", "Same", 100_000)]);
    }
    let artists = [
        artists[0].clone(),
        artists[1].clone(),
        artist("Twins", vec![file("Twins", "Same", 100_000, None)]),
    ];
    let (resolution, _, _) = run(&artists, &[], &mut Cache::in_memory(), &mut catalogue);
    assert_eq!(
        resolution.artists["Hollow Marsh"],
        Outcome::Unclear {
            apple_music_artist_ids: vec![id(31), id(32)]
        }
    );
    assert_eq!(
        resolution.artists["Twins"],
        Outcome::Unclear {
            apple_music_artist_ids: vec![id(51), id(52)]
        }
    );
    // Three songs, none in the catalogue: the fourth is never searched.
    assert_eq!(resolution.artists["Quiet"], Outcome::NotFound);
    // Each: one artist search; then one song search + one artist lookup,
    // three song searches, and two song lists.
    assert_eq!(catalogue.requests.len(), 3 + 2 + 3 + 2);
    assert!(!catalogue.requests.iter().any(|r| r.contains("Four")));
}

#[test]
fn a_song_search_confirms_every_candidate_id_before_deciding_unclear() {
    let mut catalogue = Scripted::default();
    // Song search returns the real artist alongside a prefix-sharing tribute
    // act and a duo listed under another member's ID; confirming every
    // candidate ID in one lookup links only the real artist.
    catalogue.songs.insert(
        "The Doors Light My Fire".into(),
        vec![
            song(10, "The Doors", "Light My Fire", 172_000),
            song(20, "The Doors Tribute", "Light My Fire", 172_500),
            song(30, "The Doors & Friends", "Light My Fire", 171_000),
        ],
    );
    catalogue.artists.insert(10, "The Doors");
    catalogue.artists.insert(20, "The Doors Tribute");
    catalogue.artists.insert(30, "Friends");
    let artists = [artist(
        "The Doors",
        vec![file("The Doors", "Light My Fire", 172_000, None)],
    )];
    let (resolution, _, _) = run(&artists, &[], &mut Cache::in_memory(), &mut catalogue);
    assert_eq!(
        resolution.artists["The Doors"],
        Outcome::Linked {
            apple_music_artist_id: id(10),
            from: FoundBy::AppleMusic
        }
    );
    assert_eq!(
        catalogue.requests,
        [
            "artists named The Doors (de)",
            "search The Doors Light My Fire (de)",
            "lookup [10, 20, 30] (de)",
        ]
    );
}

#[test]
fn a_refusal_pauses_once_then_stops_the_lookups_and_the_sync_goes_on() {
    let artists = [
        artist("First", vec![file("First", "A", 1000, None)]),
        artist("Second", vec![file("Second", "B", 1000, None)]),
        artist("Third", vec![file("Third", "C", 1000, None)]),
    ];
    let mut catalogue = Scripted::default();
    catalogue
        .songs
        .insert("First A".into(), vec![song(1, "First", "A", 1000)]);
    catalogue.artists.insert(1, "First");
    // The first artist search is refused and passes on its second try; its
    // song-search ID is confirmed immediately before the second artist's
    // search is refused twice.
    catalogue.refuse = BTreeSet::from([1, 5, 6]);
    let (resolution, steps, waits) = run(&artists, &[], &mut Cache::in_memory(), &mut catalogue);
    assert_eq!(
        resolution.artists["First"],
        Outcome::Linked {
            apple_music_artist_id: id(1),
            from: FoundBy::AppleMusic
        }
    );
    assert_eq!(resolution.artists["Second"], Outcome::NotLookedUp);
    assert_eq!(resolution.artists["Third"], Outcome::NotLookedUp);
    assert_eq!(
        resolution.failure.as_deref(),
        Some("Apple Music refused the request: HTTP 403")
    );
    assert_eq!(waits.marks, 1);
    assert_eq!(
        waits.waits,
        [
            apple_music::BACK_OFF,
            apple_music::SPACING,
            apple_music::SPACING,
            apple_music::SPACING,
            apple_music::BACK_OFF,
        ]
    );
    assert_eq!(
        steps
            .iter()
            .filter(|s| s.starts_with("SlowingDown"))
            .count(),
        2
    );
    assert_eq!(resolution.ids(), BTreeMap::from([("First".into(), id(1))]));

    // No network at all: one try, nothing kept, nothing linked.
    let mut offline = Scripted {
        unreachable: true,
        ..Scripted::default()
    };
    let mut cache = Cache::in_memory();
    let (resolution, _, _) = run(&artists, &[], &mut cache, &mut offline);
    assert_eq!(offline.requests.len(), 1);
    assert!(resolution.failure.unwrap().contains("could not be reached"));
    assert!(cache.get("de", "First").is_none());
}

#[test]
fn found_ids_go_into_m4a_files_of_the_artists_own_songs_without_one() {
    let mut catalogue = Scripted::default();
    catalogue
        .songs
        .insert("Solo A".into(), vec![song(5, "Solo", "A", 1000)]);
    catalogue.artists.insert(5, "Solo");
    let mut flac = file("Solo", "B", 1000, None);
    flac.m4a = false;
    let artists = [artist(
        "Solo",
        vec![
            file("Solo", "A", 1000, None),
            flac,
            file("Solo & Guest", "C", 1000, None),
        ],
    )];
    let (resolution, _, _) = run(&artists, &[], &mut Cache::in_memory(), &mut catalogue);
    let writes: Vec<_> = tags_to_write(&artists, &resolution)
        .into_iter()
        .map(|(s, id)| (s.song.title.as_str(), id.get()))
        .collect();
    assert_eq!(writes, [("A", 5)]);
}

/// A cache file of this test's own, in a state directory removed first.
fn cache_file(name: &str) -> (PathBuf, PathBuf) {
    let directory = std::env::temp_dir().join(format!(
        "rustunes-artist-resolve-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    let file = cache::path(&directory);
    (directory, file)
}

#[test]
fn an_interrupted_run_keeps_every_answer_it_had() {
    let (directory, file) = cache_file("interrupted");
    let artists = [
        artist("First", vec![file_of("First", "A")]),
        artist("Second", vec![file_of("Second", "B")]),
    ];
    let mut catalogue = Scripted::default();
    catalogue.named.insert("First".into(), vec![1]);
    catalogue
        .listed
        .insert(1, vec![song(1, "First", "A", 1000)]);
    // The run stops (Ctrl-C, a closed pipe) as the second artist starts.
    let mut cache = Cache::open(file.clone()).unwrap();
    let stopped = resolve(
        &artists,
        "de",
        &[],
        &mut cache,
        &mut catalogue,
        &mut Waits::default(),
        NOW,
        &mut |step| match step {
            Step::LookingUp { done: 1, .. } => anyhow::bail!("interrupted"),
            _ => Ok(()),
        },
    );
    assert!(stopped.is_err());
    drop(cache);
    // The next run asks Apple only about the artist it never reached.
    let mut next = Scripted::default();
    let (resolution, _, _) = run(&artists, &[], &mut Cache::open(file).unwrap(), &mut next);
    assert_eq!(resolution.ids()["First"], id(1));
    assert_eq!(next.requests[0], "artists named Second (de)");
    assert!(next.requests.iter().all(|r| !r.contains("First")));
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn a_run_that_waits_for_another_uses_its_answers_and_asks_apple_nothing() {
    let (directory, file) = cache_file("waits");
    let artists = [artist("First", vec![file_of("First", "A")])];
    let mut holder = Cache::open(file.clone()).unwrap();
    holder.lock(&mut || panic!("nobody holds it")).unwrap();
    let (told, heard) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let mut cache = Cache::open(file).unwrap();
        let mut catalogue = Scripted::default();
        let mut steps = Vec::new();
        let resolution = resolve(
            &artists,
            "de",
            &[],
            &mut cache,
            &mut catalogue,
            &mut Waits::default(),
            NOW,
            &mut |step| {
                if matches!(step, Step::Waiting) {
                    told.send(()).unwrap();
                }
                steps.push(format!("{step:?}"));
                Ok(())
            },
        )
        .unwrap();
        (resolution, steps, catalogue.requests)
    });
    heard.recv().unwrap();
    holder.put(
        "de",
        Entry::Found {
            name: "First".into(),
            apple_music_artist_id: id(1),
            checked: NOW,
        },
    );
    holder.save().unwrap();
    drop(holder);
    let (resolution, steps, requests) = waiter.join().unwrap();
    assert_eq!(steps, ["Waiting"]);
    assert!(requests.is_empty());
    assert_eq!(
        resolution.artists["First"],
        Outcome::Linked {
            apple_music_artist_id: id(1),
            from: FoundBy::Saved
        }
    );
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn a_run_with_nothing_to_ask_takes_no_lock() {
    let (directory, file) = cache_file("no-lock");
    let mut cache = Cache::open(file.clone()).unwrap();
    cache.put(
        "de",
        Entry::Found {
            name: "First".into(),
            apple_music_artist_id: id(1),
            checked: NOW,
        },
    );
    cache.save().unwrap();
    // Another run holds the lock; this one never waits for it.
    let mut holder = Cache::open(file.clone()).unwrap();
    holder.lock(&mut || panic!("nobody holds it")).unwrap();
    let artists = [artist("First", vec![file_of("First", "A")])];
    let mut catalogue = Scripted::default();
    let (resolution, steps, _) = run(&artists, &[], &mut cache, &mut catalogue);
    assert!(steps.is_empty() && catalogue.requests.is_empty());
    assert_eq!(resolution.ids()["First"], id(1));
    drop(holder);
    std::fs::remove_dir_all(&directory).unwrap();
}

fn file_of(artist: &str, title: &str) -> SongFile {
    file(artist, title, 1000, None)
}

#[test]
fn a_song_search_confirmation_survives_a_later_interruption_or_http_error() {
    let (directory, file_path) = cache_file("confirm-incremental");
    let artists = [
        artist("First", vec![file_of("First", "A")]),
        artist("Second", vec![file_of("Second", "B")]),
    ];
    let mut catalogue = Scripted::default();
    catalogue
        .songs
        .insert("First A".into(), vec![song(1, "First", "A", 1000)]);
    catalogue.artists.insert(1, "First");
    // Interruption as the second artist starts must keep First's confirmed ID.
    let mut cache = Cache::open(file_path.clone()).unwrap();
    let stopped = resolve(
        &artists,
        "de",
        &[],
        &mut cache,
        &mut catalogue,
        &mut Waits::default(),
        NOW,
        &mut |step| match step {
            Step::LookingUp { done: 1, .. } => anyhow::bail!("interrupted"),
            _ => Ok(()),
        },
    );
    assert!(stopped.is_err());
    drop(cache);
    let saved_cache = Cache::open(file_path).unwrap();
    assert!(matches!(
        saved_cache.get("de", "First"),
        Some(Entry::Found { apple_music_artist_id, .. }) if *apple_music_artist_id == id(1)
    ));
    std::fs::remove_dir_all(&directory).unwrap();

    // A later HTTP error on Second must not discard First's confirmed ID.
    let mut catalogue = Scripted::default();
    catalogue
        .songs
        .insert("First A".into(), vec![song(1, "First", "A", 1000)]);
    catalogue.artists.insert(1, "First");
    // Requests: 1 = artists named First, 2 = search First A, 3 = lookup [1],
    // 4 & 5 = artists named Second (refused twice).
    catalogue.refuse = BTreeSet::from([4, 5]);
    let mut cache = Cache::in_memory();
    let (resolution, _, _) = run(&artists, &[], &mut cache, &mut catalogue);
    assert_eq!(
        resolution.artists["First"],
        Outcome::Linked {
            apple_music_artist_id: id(1),
            from: FoundBy::AppleMusic
        }
    );
    assert_eq!(resolution.artists["Second"], Outcome::NotLookedUp);
    assert!(resolution.failure.is_some());
}

#[test]
fn case_and_punctuation_variants_share_one_lookup_and_tag_resolution() {
    // Two spellings of the same album artist trigger only one lookup sequence
    // and both receive the ID.
    let mut catalogue = Scripted::default();
    catalogue.named.insert("The Lanterns".into(), vec![11]);
    catalogue
        .listed
        .insert(11, vec![song(11, "The Lanterns", "Paper Boats", 200_000)]);
    let artists = [
        artist(
            "The Lanterns",
            vec![file("The Lanterns", "Paper Boats", 200_000, None)],
        ),
        artist(
            "the lanterns",
            vec![file("the lanterns", "Harbour", 180_000, None)],
        ),
    ];
    let mut cache = Cache::in_memory();
    let (resolution, _, _) = run(&artists, &[], &mut cache, &mut catalogue);
    assert_eq!(
        catalogue.requests,
        ["artists named The Lanterns (de)", "songs of 11 (de)"]
    );
    assert_eq!(resolution.ids()["The Lanterns"], id(11));
    assert_eq!(resolution.ids()["the lanterns"], id(11));
    // Both spellings' untagged files get the looked-up tag.
    let writes: Vec<_> = tags_to_write(&artists, &resolution)
        .into_iter()
        .map(|(s, id)| (s.song.title.as_str(), id.get()))
        .collect();
    assert_eq!(writes, [("Paper Boats", 11), ("Harbour", 11)]);

    // An `atID` tag on one spelling resolves the other spelling too without
    // looking it up on Apple Music.
    let tagged_variants = [
        artist(
            "Guns N' Roses",
            vec![file("Guns N' Roses", "One", 1000, Some(77))],
        ),
        artist(
            "guns n\u{2019} roses",
            vec![file("guns n\u{2019} roses", "Two", 1000, None)],
        ),
    ];
    let mut quiet = Scripted::default();
    let (resolution, _, _) = run(&tagged_variants, &[], &mut Cache::in_memory(), &mut quiet);
    assert!(quiet.requests.is_empty());
    assert_eq!(
        resolution.artists["Guns N' Roses"],
        Outcome::Linked {
            apple_music_artist_id: id(77),
            from: FoundBy::Tag
        }
    );
    assert_eq!(
        resolution.artists["guns n\u{2019} roses"],
        Outcome::Linked {
            apple_music_artist_id: id(77),
            from: FoundBy::Tag
        }
    );
}

#[test]
fn post_lock_cache_trouble_is_reported() {
    let (directory, file_path) = cache_file("post-lock-trouble");
    // Open when no file exists: no trouble yet.
    let mut cache = Cache::open(file_path.clone()).unwrap();
    assert_eq!(cache.trouble, None);
    // Another process writes a damaged file before this run takes the lock.
    std::fs::create_dir_all(&directory).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(&file_path, b"{").unwrap();
    std::fs::set_permissions(&file_path, std::fs::Permissions::from_mode(0o600)).unwrap();

    let artists = [artist("First", vec![file_of("First", "A")])];
    let mut catalogue = Scripted::default();
    let (_, steps, _) = run(&artists, &[], &mut cache, &mut catalogue);
    assert!(
        steps.iter().any(|s| s.starts_with("CacheTrouble(Damaged")),
        "{steps:?}"
    );
    assert!(directory.join("artist-links.json.damaged").exists());
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn damaged_cache_is_rotated_and_reported_even_when_tags_or_overrides_answer_every_artist() {
    let (directory, file_path) = cache_file("damaged-with-overrides");
    std::fs::create_dir_all(&directory).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(&file_path, b"{").unwrap();
    std::fs::set_permissions(&file_path, std::fs::Permissions::from_mode(0o600)).unwrap();

    let mut cache = Cache::open(file_path.clone()).unwrap();
    // Still untouched while unlocked.
    assert!(file_path.exists());
    assert!(!directory.join("artist-links.json.damaged").exists());

    let artists = [
        artist("Tagged", vec![file("Tagged", "A", 1000, Some(7))]),
        artist("Set By Hand", vec![file("Set By Hand", "B", 1000, None)]),
    ];
    let overrides = [("Set By Hand".into(), Override::Id(id(42)))];
    let mut catalogue = Scripted::default();
    let (resolution, steps, waits) = run(&artists, &overrides, &mut cache, &mut catalogue);
    assert!(catalogue.requests.is_empty());
    assert!(waits.waits.is_empty());
    assert_eq!(resolution.ids()["Tagged"], id(7));
    assert_eq!(resolution.ids()["Set By Hand"], id(42));
    assert!(
        steps.iter().any(|s| s.starts_with("CacheTrouble(Damaged")),
        "{steps:?}"
    );
    assert!(directory.join("artist-links.json.damaged").exists());
    assert!(!file_path.exists());
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn unconvertible_flacs_do_not_take_part_in_artist_lookups() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../music-protocol/tests/fixtures/tone-flac.flac");
    let mut source = music_protocol::media::mpeg::read(&fixture).unwrap();
    source.metadata.title = vec!["Paper Boats".into()];
    source.metadata.artist = vec!["The Lanterns".into()];
    source.metadata.album = vec!["Harbour".into()];
    assert!(other_linkable(&source, "song.flac", false).is_none());
    assert!(other_linkable(&source, "song.flac", true).is_some());

    let mut hi_bit = source.clone();
    hi_bit.stream.as_mut().unwrap().bits_per_sample = 32;
    assert!(other_linkable(&hi_bit, "song.flac", true).is_none());

    let mut surround = source;
    surround.stream.as_mut().unwrap().encoded.channels = 6;
    assert!(other_linkable(&surround, "song.flac", true).is_none());
}

#[test]
fn a_false_positive_on_song_one_keeps_trying_the_next_songs_without_requerying_it() {
    let mut catalogue = Scripted::default();
    // Song 1 matches only a tribute act (passes `credited_first`, rejected by
    // `artists()`). Song 2 returns that same tribute act plus the real artist.
    catalogue.songs.insert(
        "The Doors First".into(),
        vec![song(20, "The Doors Tribute", "First", 172_000)],
    );
    catalogue.songs.insert(
        "The Doors Second".into(),
        vec![
            song(20, "The Doors Tribute", "Second", 180_000),
            song(10, "The Doors", "Second", 180_000),
        ],
    );
    catalogue.artists.insert(10, "The Doors");
    catalogue.artists.insert(20, "The Doors Tribute");
    let artists = [artist(
        "The Doors",
        vec![
            file("The Doors", "First", 172_000, None),
            file("The Doors", "Second", 180_000, None),
        ],
    )];
    let (resolution, _, _) = run(&artists, &[], &mut Cache::in_memory(), &mut catalogue);
    assert_eq!(
        resolution.artists["The Doors"],
        Outcome::Linked {
            apple_music_artist_id: id(10),
            from: FoundBy::AppleMusic
        }
    );
    assert_eq!(
        catalogue.requests,
        [
            "artists named The Doors (de)",
            "search The Doors First (de)",
            "lookup [20] (de)",
            "search The Doors Second (de)",
            "lookup [10] (de)",
        ]
    );
}

#[test]
fn tag_settled_artists_refresh_found_by_lookup_after_waiting_on_the_lock() {
    let (directory, file_path) = cache_file("tag-refresh-after-wait");
    let artists = [
        artist(
            "Tagged",
            vec![
                file("Tagged", "Has Tag", 1000, Some(7)),
                file("Tagged", "Needs Tag", 1000, None),
            ],
        ),
        artist("Waiting", vec![file_of("Waiting", "Song")]),
    ];
    let mut holder = Cache::open(file_path.clone()).unwrap();
    holder.lock(&mut || panic!("nobody holds it")).unwrap();
    let (told, heard) = std::sync::mpsc::channel();
    let waiter_artists = artists.clone();
    let waiter = std::thread::spawn(move || {
        let mut cache = Cache::open(file_path).unwrap();
        let mut catalogue = Scripted::default();
        let resolution = resolve(
            &waiter_artists,
            "de",
            &[],
            &mut cache,
            &mut catalogue,
            &mut Waits::default(),
            NOW,
            &mut |step| {
                if matches!(step, Step::Waiting) {
                    told.send(()).unwrap();
                }
                Ok(())
            },
        )
        .unwrap();
        (resolution, catalogue.requests)
    });
    heard.recv().unwrap();
    holder.put(
        "de",
        Entry::Found {
            name: "Tagged".into(),
            apple_music_artist_id: id(7),
            checked: NOW,
        },
    );
    holder.put(
        "de",
        Entry::Found {
            name: "Waiting".into(),
            apple_music_artist_id: id(1),
            checked: NOW,
        },
    );
    holder.save().unwrap();
    drop(holder);
    let (resolution, requests) = waiter.join().unwrap();
    assert!(requests.is_empty());
    let writes: Vec<_> = tags_to_write(&artists, &resolution)
        .into_iter()
        .map(|(s, id)| (s.song.title.as_str(), id.get()))
        .collect();
    assert!(
        writes.contains(&("Needs Tag", 7)),
        "expected tag-settled artist's untagged song to be written after lock reload: {writes:?}"
    );
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn profile_skipped_m4a_files_do_not_take_part_in_artist_lookups() {
    let max_audio = music_protocol::protocol::transfer::MAX_AUDIO;
    // AAC .m4a profile checks match the insert-batch planner.
    let aac_fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../music-protocol/tests/fixtures/tone-aac.m4a");
    let aac = music_protocol::media::mpeg::read(&aac_fixture).unwrap();
    assert!(other_linkable(&aac, "song.m4a", false).is_some());

    let mut oversized_aac = aac.clone();
    oversized_aac.fingerprint.file_bytes = max_audio + 1;
    assert!(other_linkable(&oversized_aac, "song.m4a", false).is_none());

    let mut bad_numbering = aac.clone();
    bad_numbering.metadata.track = Some(5);
    bad_numbering.metadata.track_total = Some(3);
    assert!(other_linkable(&bad_numbering, "song.m4a", false).is_none());

    let mut unsupported_rate = aac.clone();
    unsupported_rate
        .stream
        .as_mut()
        .unwrap()
        .encoded
        .sample_rate = 192_000;
    assert!(other_linkable(&unsupported_rate, "song.m4a", false).is_none());

    let mut zero_samples = aac;
    zero_samples.stream.as_mut().unwrap().valid_samples = 0;
    assert!(other_linkable(&zero_samples, "song.m4a", false).is_none());

    // ALAC .m4a profile checks match source validation.
    let alac_fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../music-protocol/tests/fixtures/tone-alac.m4a");
    let read_alac = || music_protocol::media::metadata::read(&alac_fixture).unwrap();
    let alac = read_alac();
    assert!(alac_linkable(&alac, 2048).is_some());
    assert!(alac_linkable(&alac, 0).is_none());
    assert!(alac_linkable(&alac, max_audio + 1).is_none());

    let mut surround_alac = read_alac();
    surround_alac.channels = 6;
    assert!(alac_linkable(&surround_alac, 2048).is_none());

    let mut invalid_depth_alac = read_alac();
    invalid_depth_alac.bit_depth = 8;
    assert!(alac_linkable(&invalid_depth_alac, 2048).is_none());

    let mut bad_alac_numbering = read_alac();
    bad_alac_numbering.track = Some(5);
    bad_alac_numbering.track_total = Some(3);
    assert!(alac_linkable(&bad_alac_numbering, 2048).is_none());

    // An ALAC .m4a whose tags fail source validation (blank album) is excluded
    // by `songs` while a valid ALAC with distinct audio beside it is kept.
    let directory =
        std::env::temp_dir().join(format!("rustunes-skipped-m4a-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../music-protocol/tests/fixtures");
    std::fs::copy(
        fixtures.join("silence-alac.m4a"),
        directory.join("valid.m4a"),
    )
    .unwrap();
    let mut blank_album = std::fs::read(fixtures.join("tone-alac.m4a")).unwrap();
    let needle = b"Format album";
    let pos = blank_album
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("fixture contains album text");
    blank_album[pos..pos + needle.len()].fill(b' ');
    std::fs::write(directory.join("skipped.m4a"), &blank_album).unwrap();
    let selection =
        crate::engine::planning::source_collection::select(&directory, &Default::default())
            .unwrap();
    let sources = crate::engine::planning::source_collection::inspect(&selection).unwrap();
    let artists = songs(&sources, false);
    let paths: Vec<&str> = artists
        .iter()
        .flat_map(|a| a.songs.iter().map(|s| s.relative_path.as_str()))
        .collect();
    assert_eq!(paths, ["valid.m4a"]);
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn duplicate_audio_sources_do_not_take_part_in_artist_lookups() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../music-protocol/tests/fixtures");
    let alac_bytes = std::fs::read(fixtures.join("tone-alac.m4a")).unwrap();
    let aac_bytes = std::fs::read(fixtures.join("tone-aac.m4a")).unwrap();

    // Duplicate ALAC .m4a files are excluded while a unique AAC .m4a stays.
    let dir_alac = std::env::temp_dir().join(format!("rustunes-dup-alac-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir_alac);
    std::fs::create_dir_all(&dir_alac).unwrap();
    std::fs::write(dir_alac.join("dup-a.m4a"), &alac_bytes).unwrap();
    std::fs::write(dir_alac.join("dup-b.m4a"), &alac_bytes).unwrap();
    std::fs::write(dir_alac.join("unique.m4a"), &aac_bytes).unwrap();
    let selection =
        crate::engine::planning::source_collection::select(&dir_alac, &Default::default()).unwrap();
    let sources = crate::engine::planning::source_collection::inspect(&selection).unwrap();
    let paths: Vec<String> = songs(&sources, false)
        .into_iter()
        .flat_map(|a| a.songs.into_iter().map(|s| s.relative_path))
        .collect();
    assert_eq!(paths, ["unique.m4a"]);
    std::fs::remove_dir_all(&dir_alac).unwrap();

    // Duplicate AAC .m4a files are excluded while a unique ALAC .m4a stays.
    let dir_aac = std::env::temp_dir().join(format!("rustunes-dup-aac-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir_aac);
    std::fs::create_dir_all(&dir_aac).unwrap();
    std::fs::write(dir_aac.join("dup-a.m4a"), &aac_bytes).unwrap();
    std::fs::write(dir_aac.join("dup-b.m4a"), &aac_bytes).unwrap();
    std::fs::write(dir_aac.join("unique.m4a"), &alac_bytes).unwrap();
    let selection =
        crate::engine::planning::source_collection::select(&dir_aac, &Default::default()).unwrap();
    let sources = crate::engine::planning::source_collection::inspect(&selection).unwrap();
    let paths: Vec<String> = songs(&sources, false)
        .into_iter()
        .flat_map(|a| a.songs.into_iter().map(|s| s.relative_path))
        .collect();
    assert_eq!(paths, ["unique.m4a"]);
    std::fs::remove_dir_all(&dir_aac).unwrap();

    // Duplicate FLAC files (when convert_flac is on) are excluded too.
    let mut flac = music_protocol::media::mpeg::read(&fixtures.join("tone-flac.flac")).unwrap();
    flac.metadata.title = vec!["Paper Boats".into()];
    flac.metadata.artist = vec!["The Lanterns".into()];
    flac.metadata.album = vec!["Harbour".into()];
    let mut flac_sources = sources;
    flac_sources.tracks.clear();
    flac_sources.duplicates.clear();
    flac_sources.mp3_tracks = vec![
        crate::engine::planning::source_collection::Mp3Track {
            relative_path: "dup-a.flac".into(),
            source: flac.clone(),
        },
        crate::engine::planning::source_collection::Mp3Track {
            relative_path: "dup-b.flac".into(),
            source: flac,
        },
    ];
    assert!(songs(&flac_sources, true).is_empty());
    flac_sources.mp3_tracks.pop();
    assert_eq!(songs(&flac_sources, true).len(), 1);
}

#[test]
fn files_with_zero_or_malformed_or_duplicate_atid_are_not_queued_for_tag_writes() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../music-protocol/tests/fixtures");
    let alac_bytes = std::fs::read(fixtures.join("tone-alac.m4a")).unwrap();
    let aac_bytes = std::fs::read(fixtures.join("tone-aac.m4a")).unwrap();

    // 1. Existing `atID = 0` atom.
    let mut zero_atid = music_protocol::media::artist_id::insert(&alac_bytes, id(1)).unwrap();
    let at = zero_atid.windows(4).position(|w| w == b"atID").unwrap();
    zero_atid[at + 20..at + 24].copy_from_slice(&[0, 0, 0, 0]);

    // 2. Malformed `atID` atom (text type 1 instead of integer).
    let mut malformed_atid = music_protocol::media::artist_id::insert(&alac_bytes, id(1)).unwrap();
    let at = malformed_atid
        .windows(4)
        .position(|w| w == b"atID")
        .unwrap();
    malformed_atid[at + 12..at + 16].copy_from_slice(&1u32.to_be_bytes());
    malformed_atid[at + 20..at + 24].copy_from_slice(b"text");

    // 3. Duplicate `atID` atoms inside `ilst` (copy the 28-byte atID atom right
    // after itself and grow `moov`, `udta`, `meta`, `ilst` by 28 bytes).
    let mut duplicate_atid = music_protocol::media::artist_id::insert(&alac_bytes, id(1)).unwrap();
    let atid_start = duplicate_atid
        .windows(4)
        .position(|w| w == b"atID")
        .unwrap()
        - 4;
    let atid_atom = duplicate_atid[atid_start..atid_start + 28].to_vec();
    duplicate_atid.splice(atid_start + 28..atid_start + 28, atid_atom);
    for kind in [b"moov", b"udta", b"meta", b"ilst"] {
        let pos = duplicate_atid.windows(4).position(|w| w == kind).unwrap() - 4;
        let size = u32::from_be_bytes(duplicate_atid[pos..pos + 4].try_into().unwrap());
        duplicate_atid[pos..pos + 4].copy_from_slice(&(size + 28).to_be_bytes());
    }

    for (label, bad_bytes) in [
        ("zero", zero_atid),
        ("malformed", malformed_atid),
        ("duplicate", duplicate_atid),
    ] {
        let dir =
            std::env::temp_dir().join(format!("rustunes-atid-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bad.m4a"), &bad_bytes).unwrap();
        std::fs::write(dir.join("clean.m4a"), &aac_bytes).unwrap();

        let selection =
            crate::engine::planning::source_collection::select(&dir, &Default::default()).unwrap();
        let sources = crate::engine::planning::source_collection::inspect(&selection).unwrap();
        let artists = songs(&sources, false);
        assert_eq!(artists.len(), 1, "{label}");
        assert_eq!(artists[0].songs.len(), 2, "{label}");

        // Neither `atID = 0` nor malformed/duplicate `atID` settles the artist
        // as tagged: resolution still uses a saved/looked-up ID.
        let mut cache = Cache::in_memory();
        let artist_name = artists[0].album_artist.clone();
        cache.put(
            "de",
            Entry::Found {
                name: artist_name.clone(),
                apple_music_artist_id: id(42),
                checked: NOW,
            },
        );
        let mut quiet = Scripted::default();
        let (resolution, _, _) = run(&artists, &[], &mut cache, &mut quiet);
        assert_eq!(
            resolution.artists[&artist_name],
            Outcome::Linked {
                apple_music_artist_id: id(42),
                from: FoundBy::Saved,
            },
            "{label}"
        );

        // Only `clean.m4a` is queued for tag writes; `bad.m4a` is left alone.
        let writes: Vec<&str> = tags_to_write(&artists, &resolution)
            .into_iter()
            .map(|(s, _)| s.relative_path.as_str())
            .collect();
        assert_eq!(writes, ["clean.m4a"], "{label}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
