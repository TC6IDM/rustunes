//! When a song in Apple Music's catalogue is one of the library's songs, so
//! its artist is the library's album artist. The rules are strict on
//! purpose: a wrong ID shows a stranger's picture on the phone, while a
//! missing one only leaves the phone's own name match in place.
use super::apple_music::Song;

/// How far a catalogue song's length may be from the library song's.
pub(super) const DURATION_TOLERANCE_MS: u64 = 3000;

/// `text` lower-cased, with every run of characters that are not letters or
/// digits made one space: "Guns N' Roses" and "guns n’ roses" fold alike.
pub(crate) fn fold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    let mut gap = false;
    for character in text.chars().flat_map(char::to_lowercase) {
        if character.is_alphanumeric() {
            if gap && !folded.is_empty() {
                folded.push(' ');
            }
            gap = false;
            folded.push(character);
        } else {
            gap = true;
        }
    }
    folded
}

/// A title without the parts the same recording's title varies in: anything
/// in brackets ("(feat. B)", "[Remastered]"), a " - " tail ("- Radio Edit")
/// and a bare "feat."/"ft." tail. Falls back to the whole title when that
/// leaves nothing.
pub(crate) fn core_title(title: &str) -> &str {
    let mut end = title.len();
    for marker in [" (", " [", " - ", " – ", " — "] {
        if let Some(at) = title.find(marker) {
            end = end.min(at);
        }
    }
    // Every marker is pure ASCII, so an ASCII case-insensitive byte search
    // always lands on a UTF-8 character boundary regardless of Unicode
    // lowercasing length changes earlier in the string.
    for marker in [" feat. ", " feat ", " ft. ", " ft ", " featuring "] {
        if let Some(at) = find_ascii_case_insensitive(title, marker) {
            end = end.min(at);
        }
    }
    let core = title[..end].trim();
    if fold(core).is_empty() {
        title.trim()
    } else {
        core
    }
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let hay = haystack.as_bytes();
    let needle = needle.as_bytes();
    hay.windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle))
}

/// One library song an artist's lookup searches with.
#[derive(Clone, Debug)]
pub(crate) struct LibrarySong {
    pub(crate) title: String,
    /// The song's own artist, which may name guests the album artist lacks.
    pub(crate) artist: String,
    pub(crate) duration_ms: u64,
}

/// Whether `song` is the recording `library`: the same title (see
/// [`core_title`]) and nearly the same length.
pub(super) fn same_recording(song: &Song, library: &LibrarySong) -> bool {
    song.is_song()
        && !fold(core_title(&library.title)).is_empty()
        && fold(core_title(&song.track_name)) == fold(core_title(&library.title))
        && song
            .track_time_ms
            .is_some_and(|ms| ms.abs_diff(library.duration_ms) <= DURATION_TOLERANCE_MS)
}

/// Whether a song credited to `credit` names `album_artist` first: alone
/// ("Artist"), or before others ("Artist & Guest", "Artist, Guest"). The
/// catalogue lists such a song under the first performer's ID, whose own
/// name is then checked.
pub(super) fn credited_first(credit: &str, album_artist: &str) -> bool {
    let artist = fold(album_artist);
    let credit = fold(credit);
    !artist.is_empty()
        && (credit == artist
            || credit
                .strip_prefix(artist.as_str())
                .is_some_and(|rest| rest.starts_with(' ')))
}

/// Whether `song` is `library` by `album_artist`: the same recording,
/// credited to the album artist first.
pub(super) fn supports(song: &Song, library: &LibrarySong, album_artist: &str) -> bool {
    credited_first(&song.artist_name, album_artist) && same_recording(song, library)
}

/// The words to search for `library`: the album artist and the title's core.
pub(super) fn search_term(library: &LibrarySong, album_artist: &str) -> String {
    format!("{} {}", album_artist.trim(), core_title(&library.title))
}

/// Up to `count` songs to search with: those whose own artist is the album
/// artist first (the catalogue lists them under that name alone), then the
/// rest, one per title.
pub(super) fn pick<'a>(
    songs: &'a [LibrarySong],
    album_artist: &str,
    count: usize,
) -> Vec<&'a LibrarySong> {
    let artist = fold(album_artist);
    let mut seen = std::collections::BTreeSet::new();
    let (own, guests): (Vec<_>, Vec<_>) = songs.iter().partition(|s| fold(&s.artist) == artist);
    own.into_iter()
        .chain(guests)
        .filter(|s| !fold(core_title(&s.title)).is_empty())
        .filter(|s| seen.insert(fold(core_title(&s.title))))
        .take(count)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(artist: &str, title: &str, ms: u64) -> Song {
        Song {
            wrapper_type: Some("track".into()),
            kind: Some("song".into()),
            artist_id: super::super::AppleMusicArtistId::new(11),
            artist_name: artist.into(),
            track_name: title.into(),
            track_time_ms: Some(ms),
        }
    }

    fn library(artist: &str, title: &str, ms: u64) -> LibrarySong {
        LibrarySong {
            title: title.into(),
            artist: artist.into(),
            duration_ms: ms,
        }
    }

    #[test]
    fn folding_ignores_case_punctuation_and_spacing() {
        assert_eq!(fold("  Guns N' Roses "), "guns n roses");
        assert_eq!(fold("guns n’ roses"), "guns n roses");
        assert_eq!(fold("AC/DC"), "ac dc");
        assert_eq!(fold("Ωμέγα Βήτα"), "ωμέγα βήτα");
        assert_eq!(fold("!!!"), "");
        // Accents are kept: a different spelling is a different name.
        assert_ne!(fold("Café Noir"), fold("Cafe Noir"));
    }

    #[test]
    fn core_titles_drop_guests_and_version_tails() {
        assert_eq!(core_title("Paper Boats (feat. Some Guest)"), "Paper Boats");
        assert_eq!(core_title("Paper Boats [Remastered 2011]"), "Paper Boats");
        assert_eq!(core_title("Paper Boats - Radio Edit"), "Paper Boats");
        assert_eq!(core_title("Paper Boats feat. Some Guest"), "Paper Boats");
        assert_eq!(core_title("Paper Boats FEAT. Some Guest"), "Paper Boats");
        assert_eq!(core_title("Paper Boats ft. Some Guest"), "Paper Boats");
        assert_eq!(core_title("(Untitled)"), "(Untitled)");
        assert_eq!(core_title("Featherweight"), "Featherweight");
        // Lowercasing that shrinks an earlier character and expands a later
        // one must not slice on the lowercased byte offset.
        assert_eq!(core_title("ẞé feat. İ"), "ẞé");
        assert_eq!(core_title("ẞa feat. İ"), "ẞa");
        assert_eq!(core_title("İ feat. X"), "İ");
    }

    #[test]
    fn a_catalogue_song_supports_only_the_same_artist_title_and_length() {
        let mine = library("The Lanterns", "Paper Boats", 200_000);
        for credit in [
            "The Lanterns",
            "the lanterns",
            // A joint entry, listed under its first performer's ID, whose
            // own name the lookup checks after.
            "The Lanterns & Some Guest",
            "The Lanterns, Some Guest",
        ] {
            assert!(
                supports(
                    &song(credit, "Paper Boats (feat. Some Guest)", 197_000),
                    &mine,
                    "The Lanterns"
                ),
                "{credit}"
            );
        }
        assert!(supports(
            &song("The Lanterns", "Paper Boats", 201_500),
            &mine,
            "The Lanterns"
        ));
        // Another artist, one credited first with a name that merely starts
        // the same, the album artist credited second, another title, or a
        // length more than 3 s off: no.
        for other in [
            song("Lanterns", "Paper Boats", 200_000),
            song("The Lanternsmith", "Paper Boats", 200_000),
            song("Some Guest & The Lanterns", "Paper Boats", 200_000),
            song("The Lanterns", "Paper Planes", 200_000),
            song("The Lanterns", "Paper Boats", 203_001),
        ] {
            assert!(!supports(&other, &mine, "The Lanterns"), "{other:?}");
        }
        let mut video = song("The Lanterns", "Paper Boats", 200_000);
        video.kind = Some("music-video".into());
        assert!(!supports(&video, &mine, "The Lanterns"));
        let mut untimed = song("The Lanterns", "Paper Boats", 200_000);
        untimed.track_time_ms = None;
        assert!(!supports(&untimed, &mine, "The Lanterns"));
        assert!(!supports(&song("", "Paper Boats", 200_000), &mine, "!!"));
    }

    #[test]
    fn songs_by_the_album_artist_alone_are_searched_first_one_per_title() {
        let songs = [
            library("The Lanterns, Some Guest", "Duet", 1),
            library("The Lanterns", "Paper Boats", 1),
            library("The Lanterns", "Paper Boats (Live)", 1),
            library("the lanterns", "Harbour", 1),
            library("The Lanterns", "Lighthouse", 1),
        ];
        let titles: Vec<_> = pick(&songs, "The Lanterns", 3)
            .into_iter()
            .map(|s| s.title.as_str())
            .collect();
        assert_eq!(titles, ["Paper Boats", "Harbour", "Lighthouse"]);
        let titles: Vec<_> = pick(&songs, "The Lanterns", 9)
            .into_iter()
            .map(|s| s.title.as_str())
            .collect();
        assert_eq!(titles, ["Paper Boats", "Harbour", "Lighthouse", "Duet"]);
        assert_eq!(
            search_term(&songs[2], "The Lanterns"),
            "The Lanterns Paper Boats"
        );
    }
}
