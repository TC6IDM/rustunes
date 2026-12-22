//! How rustunes sends artists: one artist credit per track, its artist
//! names split on the separators people type and joined with one separator,
//! and one album artist shared by the tracks of an album.
//!
//! The phone keeps one artist and one album artist per track, and builds
//! Library > Artists and the artist pages from the album artist
//! (docs/04-media-library-database.md, sections 5.4 and 7.2). A track
//! without an album artist is filed under its whole artist credit, so
//! "Main; Guest" becomes an Artists entry and an album of its own.
//! [`album_artists`] gives every track of an album the artist they share
//! instead, while each track keeps its whole artist credit. Nothing here reads or writes a file: the choice goes out as
//! [`Credits`], which the projection sends in place of the artist tags.

use std::collections::BTreeSet;

use music_protocol::media::credits::Credits;
use music_protocol::media::metadata::tag_values;

/// The text placed between artists when no other is configured.
pub const DEFAULT_SEPARATOR: &str = "; ";

/// Why a separator cannot be used, or `None` when it can. It holds a space,
/// something besides spaces, and no letter, digit or control character:
/// [`split`] splits on it wherever it appears, and such a separator can
/// never appear inside a word ("and" would split "Zq Sander", "/" "Zq/Zr").
pub fn separator_problem(separator: &str) -> Option<&'static str> {
    if separator.is_empty() {
        return Some("the separator is empty");
    }
    if separator.chars().any(char::is_control) {
        return Some("the separator contains a control character");
    }
    if separator.chars().all(char::is_whitespace) {
        return Some("the separator has only spaces");
    }
    if separator.chars().any(char::is_alphanumeric) {
        return Some("the separator has a letter or a digit");
    }
    if !separator.chars().any(char::is_whitespace) {
        return Some("the separator has no space");
    }
    None
}

/// The names in `values`, the values of one artist field in file order.
///
/// A separator counts only when whitespace touches it, so a name such as
/// "Zq/Zr" is never split:
/// - `;` `/` `&` with whitespace on at least one side;
/// - `feat.` `ft.` `feat` `ft` `featuring`, in any case, as separate words;
/// - a lowercase `x` with whitespace on both sides;
/// - `separator` itself, as typed, so a credit joined by [`join`] splits
///   back into the same names. A usable separator ([`separator_problem`])
///   has a space and no letter or digit, so it never splits a word.
///
/// A bracketed credit is unwrapped first ("A (feat. B)" reads as "A feat.
/// B"). Each name is trimmed of spaces, tabs and commas; empty names are
/// dropped, and so is a name already listed in another case, keeping the
/// first spelling. A value of only spaces is no value.
pub fn split<S: AsRef<str>>(values: &[S], separator: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen = BTreeSet::new();
    for value in values {
        let value = value.as_ref();
        if value.trim().is_empty() {
            continue;
        }
        let unwrapped = unwrap_brackets(value);
        let pieces: Vec<&str> = if separator.is_empty() {
            vec![unwrapped.as_str()]
        } else {
            unwrapped.split(separator).collect()
        };
        for piece in pieces {
            for part in split_text(piece) {
                let name = part.trim_matches([' ', '\t', ',']);
                if !name.is_empty() && seen.insert(fold(name)) {
                    names.push(name.to_owned());
                }
            }
        }
    }
    names
}

/// `names` joined with `separator`.
pub fn join<S: AsRef<str>>(names: &[S], separator: &str) -> String {
    names
        .iter()
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join(separator)
}

/// Case-insensitive identity of a name: what [`split`] compares to drop a
/// name listed twice, and what the album-artist rule compares across tracks.
/// Each character is lowercased on its own, with no fuller case folding, so
/// "Zq Straße" and "ZQ STRASSE" stay two names.
pub fn fold(name: &str) -> String {
    name.chars().flat_map(char::to_lowercase).collect()
}

fn ascii_word_at(chars: &[char], at: usize, word: &str) -> bool {
    let word: Vec<char> = word.chars().collect();
    chars.len() >= at + word.len()
        && chars[at..at + word.len()]
            .iter()
            .zip(&word)
            .all(|(c, w)| c.to_ascii_lowercase() == *w)
}

fn whitespace_run(chars: &[char], at: usize) -> usize {
    chars[at..].iter().take_while(|c| c.is_whitespace()).count()
}

/// The index right after a credit keyword (`feat.`, `ft.`, `feat`, `ft` or
/// `featuring`, in any case) at `word`, before any trailing whitespace.
fn credit_word_end(chars: &[char], word: usize) -> Option<usize> {
    for (keyword, dotted) in [("feat", true), ("ft", true), ("featuring", false)] {
        if !ascii_word_at(chars, word, keyword) {
            continue;
        }
        let end = word + keyword.len();
        if dotted && chars.get(end) == Some(&'.') {
            return Some(end + 1);
        }
        if whitespace_run(chars, end.min(chars.len())) > 0 {
            return Some(end);
        }
    }
    None
}

/// The end of the separator that starts at `at`, if one does; the
/// alternatives are tried in the order below. `at_start` is true at index 0
/// of a segment or right after a consumed separator, where credit words no
/// longer have leading whitespace of their own.
fn separator_at(chars: &[char], at: usize, at_start: bool) -> Option<usize> {
    let symbol = |c: char| matches!(c, ';' | '/' | '&');
    let lead = whitespace_run(chars, at);
    // \s+[;/&]\s*
    if lead > 0 && chars.get(at + lead).copied().is_some_and(symbol) {
        let end = at + lead + 1;
        return Some(end + whitespace_run(chars, end));
    }
    // \s*[;/&]\s+
    if chars.get(at + lead).copied().is_some_and(symbol) {
        let end = at + lead + 1;
        let trail = whitespace_run(chars, end);
        if trail > 0 {
            return Some(end + trail);
        }
    }
    let word = at + lead;
    // (?:feat\.|ft\.)\s* or (?:feat|ft|featuring)\s+, any case, preceded by
    // whitespace or starting a segment.
    if (lead > 0 || at_start)
        && let Some(after_word) = credit_word_end(chars, word)
    {
        return Some(after_word + whitespace_run(chars, after_word));
    }
    // \s+x\s+
    if lead > 0 && chars.get(word) == Some(&'x') {
        let trail = whitespace_run(chars, word + 1);
        if trail > 0 {
            return Some(word + 1 + trail);
        }
    }
    None
}

fn split_text(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut at = 0;
    while at < chars.len() {
        match separator_at(&chars, at, at == start) {
            Some(end) => {
                parts.push(chars[start..at].iter().collect());
                start = end;
                at = end;
            }
            None => at += 1,
        }
    }
    parts.push(chars[start..].iter().collect());
    parts
}

/// The end of a bracketed credit starting at `at` (whitespace, an opening
/// bracket, a credit word, its names, a closing bracket), with the span of
/// the word and names it keeps.
fn bracketed_at(chars: &[char], at: usize) -> Option<(usize, usize, usize)> {
    let lead = whitespace_run(chars, at);
    if lead == 0 || !matches!(chars.get(at + lead), Some('(' | '[')) {
        return None;
    }
    let word = at + lead + 1 + whitespace_run(chars, at + lead + 1);
    let after_word = credit_word_end(chars, word)?;
    let names = after_word + whitespace_run(chars, after_word);
    // [^)\]]+? then \s*[)\]]: the names run to the first closing bracket,
    // without the whitespace before it, and are not empty.
    let close = names + chars[names..].iter().position(|c| matches!(c, ')' | ']'))?;
    let mut names_end = close;
    while names_end > names && chars[names_end - 1].is_whitespace() {
        names_end -= 1;
    }
    if names_end == names {
        // Only whitespace before the bracket: the expression still matches
        // when it can lend one of two or more spaces to the names.
        return (close - after_word >= 2).then_some((close + 1, word, close));
    }
    Some((close + 1, word, names_end))
}

/// "A (feat. B)" as "A feat. B", for every bracketed credit.
fn unwrap_brackets(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut at = 0;
    while at < chars.len() {
        if let Some((end, keep_start, keep_end)) = bracketed_at(&chars, at) {
            out.push(' ');
            out.extend(&chars[keep_start..keep_end]);
            at = end;
        } else {
            out.push(chars[at]);
            at += 1;
        }
    }
    out
}

/// Where a track's album artist comes from.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum AlbumArtistMode {
    /// One album artist shared by the tracks of an album (the default).
    #[default]
    Shared,
    /// The file's own album-artist tag, as before; without one the phone
    /// files the track under its whole artist credit.
    Tags,
}

impl AlbumArtistMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Tags => "tags",
        }
    }
}

/// How artists are sent: where album artists come from, and the text placed
/// between the names of an artist credit.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Settings {
    pub album_artist: AlbumArtistMode,
    pub separator: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            album_artist: AlbumArtistMode::Shared,
            separator: DEFAULT_SEPARATOR.to_owned(),
        }
    }
}

/// Where a track sits: the album it names, its place on it, and its file.
#[derive(Clone, Copy, Debug)]
pub struct Placement<'a> {
    pub album: &'a str,
    pub disc_number: Option<u32>,
    pub track_number: Option<u32>,
    pub path: &'a str,
    pub compilation: bool,
}

impl Placement<'_> {
    /// Its place in its album's order: lowest disc, then track, then path.
    fn order(&self) -> (u32, u32, &str) {
        (
            self.disc_number.unwrap_or(1),
            self.track_number.unwrap_or(0),
            self.path,
        )
    }
}

/// One track's artist tags, as read: the values of each field in file
/// order. [`assign`] reads them.
#[derive(Clone, Debug)]
pub struct TrackTags<'a> {
    pub placement: Placement<'a>,
    pub artist: &'a [String],
    pub sort_artist: &'a [String],
    pub album_artist: &'a [String],
    pub sort_album_artist: &'a [String],
    /// Whether repeated `sort_artist` entries are joined with `", "` (a FLAC's
    /// Vorbis comments, docs/04-media-library-database.md section 5.3).
    pub join_sort_artist: bool,
}

/// One track's artist names, split from its tags ([`split`]): what the
/// album-artist rule ([`album_artists`]) reads.
#[derive(Clone, Debug)]
pub struct TrackNames<'a> {
    pub placement: Placement<'a>,
    /// The names of its artist credit.
    pub artists: &'a [String],
    /// The names of its album-artist tag, empty without one.
    pub album_artists: &'a [String],
}

/// The album-artist rule that chose a track's album artist.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    /// Its own album-artist tag.
    Tag,
    /// The artist every track of the album names.
    Common,
    /// The artist of the album of that name already on the phone, which
    /// every track of the album names too (only for a run that adds to the
    /// phone's albums).
    PhoneAlbum,
    /// No artist is on every track: the first one the track names.
    FirstListed,
}

impl Rule {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tag => "tag",
            Self::Common => "common",
            Self::PhoneAlbum => "phone_album",
            Self::FirstListed => "first_listed",
        }
    }
}

/// A track's album artist and the rule that chose it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub name: String,
    pub rule: Rule,
}

/// An album already on the phone, which a track sent alone may join.
#[derive(Clone, Debug)]
pub struct ExistingAlbum<'a> {
    pub album: &'a str,
    pub album_artist: &'a str,
}

/// The form of an album name that tells albums apart: the name as it is, or
/// in lowercase when it is all ASCII. Two names have the same key exactly
/// when the collection planner takes them for one album name (exactly, or
/// ignoring ASCII case when both are ASCII). The album-artist rule and the
/// plan's album lines both group by it.
pub fn album_key(name: &str) -> String {
    if name.is_ascii() {
        name.to_ascii_lowercase()
    } else {
        name.to_owned()
    }
}

/// The names a track names for the album-artist rule: those of its
/// album-artist tag when it has one, else those of its artist credit.
fn named<'a>(track: &TrackNames<'a>) -> &'a [String] {
    if track.album_artists.is_empty() {
        track.artists
    } else {
        track.album_artists
    }
}

/// The albums of `tracks`, each a list of indices: tracks with the same
/// album key ([`album_key`]) that name a common artist, directly or through
/// other tracks of that album name (A names one of B's artists, B one of
/// C's). Same-named albums by other artists stay apart. Compilations are
/// left out.
fn albums(tracks: &[TrackNames<'_>]) -> Vec<Vec<usize>> {
    let mut by_name: std::collections::BTreeMap<String, Vec<usize>> = Default::default();
    for (index, track) in tracks.iter().enumerate() {
        if !track.placement.compilation {
            by_name
                .entry(album_key(track.placement.album))
                .or_default()
                .push(index);
        }
    }
    let folded: Vec<BTreeSet<String>> = tracks
        .iter()
        .map(|t| named(t).iter().map(|n| fold(n)).collect())
        .collect();
    let mut albums = Vec::new();
    for members in by_name.into_values() {
        // Union-find over the members, by position in `members`.
        let mut parent: Vec<usize> = (0..members.len()).collect();
        fn root(parent: &mut [usize], mut at: usize) -> usize {
            while parent[at] != at {
                parent[at] = parent[parent[at]];
                at = parent[at];
            }
            at
        }
        for i in 0..members.len() {
            for j in 0..i {
                if !folded[members[i]].is_disjoint(&folded[members[j]]) {
                    let (a, b) = (root(&mut parent, i), root(&mut parent, j));
                    parent[a] = b;
                }
            }
        }
        let mut parts: std::collections::BTreeMap<usize, Vec<usize>> = Default::default();
        for (position, &index) in members.iter().enumerate() {
            parts
                .entry(root(&mut parent, position))
                .or_default()
                .push(index);
        }
        albums.extend(parts.into_values());
    }
    albums
}

/// The album artist of each track of `tracks`, in their order, under
/// [`AlbumArtistMode::Shared`]; `None` for a compilation, which keeps its
/// own tag.
///
/// A track names the artists of its album-artist tag when it has one, else
/// those of its artist credit. Tracks are one album when they have the same
/// album name ([`album_key`]) and name a common artist, directly or through
/// other tracks of that name ([`albums`]), so same-named albums by other
/// artists stay apart. A track whose album-artist tag names one artist
/// keeps it. Every other track takes, in this order:
/// - the artist of the one album of that name in `existing` whose artist
///   every track of its album names (a run that adds to the phone's albums
///   passes them, since it may send only some tracks of an album; a run that
///   sends the whole library passes none);
/// - the artist every track of its album names: the one listed first on the
///   album's first track (lowest disc, then track, then path), spelled as
///   that track spells it;
/// - the first artist the track names.
///
/// The first two rules decide for the whole album at once: one track never
/// joins an album on the phone while the rest of its album goes to another.
/// Names are compared by [`fold`].
///
/// The result depends only on `tracks` and `existing`, not on their order.
pub fn album_artists(
    tracks: &[TrackNames<'_>],
    existing: &[ExistingAlbum<'_>],
) -> Vec<Option<Choice>> {
    let mut choices = vec![None; tracks.len()];
    for mut members in albums(tracks) {
        members.sort_by_key(|&i| tracks[i].placement.order());
        let sets: Vec<BTreeSet<String>> = members
            .iter()
            .map(|&i| named(&tracks[i]).iter().map(|n| fold(n)).collect())
            .collect();
        let named_by_every_track = |name: &str| sets.iter().all(|set| set.contains(&fold(name)));
        let key = album_key(tracks[members[0]].placement.album);
        let on_phone: Vec<&str> = existing
            .iter()
            .filter(|phone_album| {
                album_key(phone_album.album) == key
                    && named_by_every_track(phone_album.album_artist)
            })
            .map(|phone_album| phone_album.album_artist)
            .collect();
        let shared = if let [name] = on_phone[..] {
            Some(Choice {
                name: name.to_owned(),
                rule: Rule::PhoneAlbum,
            })
        } else {
            named(&tracks[members[0]])
                .iter()
                .find(|name| named_by_every_track(name))
                .map(|name| Choice {
                    name: name.clone(),
                    rule: Rule::Common,
                })
        };
        for &index in &members {
            let track = &tracks[index];
            choices[index] = if track.album_artists.len() == 1 {
                Some(Choice {
                    name: track.album_artists[0].clone(),
                    rule: Rule::Tag,
                })
            } else if let Some(shared) = &shared {
                Some(shared.clone())
            } else {
                named(track).first().map(|name| Choice {
                    name: name.clone(),
                    rule: Rule::FirstListed,
                })
            };
        }
    }
    choices
}

/// A track's credits, and the album-artist rule that files it under its
/// album artist (or, without one, its artist): `None` when nothing but its
/// tags decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assigned {
    pub credits: Credits,
    pub rule: Option<Rule>,
}

/// The [`TrackTags`] of either reader's tags, which name the fields alike.
macro_rules! track_tags {
    ($tags:expr, $path:expr, $join_sort_artist:expr) => {{
        let tags = $tags;
        TrackTags {
            placement: Placement {
                album: tag_values(&tags.album).next().unwrap_or_default(),
                disc_number: tags.disc,
                track_number: tags.track,
                path: $path,
                compilation: tags.compilation == Some(true),
            },
            artist: &tags.artist,
            sort_artist: &tags.sort_artist,
            album_artist: &tags.album_artist,
            sort_album_artist: &tags.sort_album_artist,
            join_sort_artist: $join_sort_artist,
        }
    }};
}

impl<'a> TrackTags<'a> {
    /// The tags of an ALAC source at `path`.
    pub fn alac(metadata: &'a music_protocol::media::metadata::Metadata, path: &'a str) -> Self {
        track_tags!(metadata, path, false)
    }

    /// The tags of another format's source at `path`.
    pub fn other(source: &'a music_protocol::media::mpeg::Source, path: &'a str) -> Self {
        track_tags!(
            &source.metadata,
            path,
            source.format() == music_protocol::media::format::Format::Flac
        )
    }
}

/// The credits of each track of `tracks`, in their order, under `settings`;
/// `None` for a track that names no artist (its projection refuses it).
///
/// Artist names in the artist and album-artist tags are split and joined with
/// the separator in every mode ([`split`] and [`join`]); sort tags are kept as written
/// without splitting. Under [`AlbumArtistMode::Tags`] the album artist is the
/// file's tag; under [`AlbumArtistMode::Shared`] it is [`album_artists`]'
/// choice, except for a compilation, which keeps its tag. An album artist is
/// sent when the file has an album-artist tag or the album artist differs from
/// the artist; without one the phone files the track under its artist. A sort
/// name is the track's own sort tag when the album artist is its own tag, else
/// the phone's default for the name.
pub fn assign(
    tracks: &[TrackTags<'_>],
    existing: &[ExistingAlbum<'_>],
    settings: &Settings,
) -> Vec<Option<Assigned>> {
    let separator = settings.separator.as_str();
    let artists: Vec<Vec<String>> = tracks.iter().map(|t| split(t.artist, separator)).collect();
    let tags: Vec<Vec<String>> = tracks
        .iter()
        .map(|t| split(t.album_artist, separator))
        .collect();
    let choices = match settings.album_artist {
        AlbumArtistMode::Tags => vec![None; tracks.len()],
        AlbumArtistMode::Shared => {
            let mut choices = vec![None; tracks.len()];
            let mut indices = Vec::new();
            let mut named = Vec::new();
            for (i, ((t, artists), tags)) in tracks.iter().zip(&artists).zip(&tags).enumerate() {
                if artists.is_empty() {
                    continue;
                }
                indices.push(i);
                named.push(TrackNames {
                    placement: t.placement,
                    artists,
                    album_artists: tags,
                });
            }
            for (index, choice) in indices.into_iter().zip(album_artists(&named, existing)) {
                choices[index] = choice;
            }
            choices
        }
    };
    tracks
        .iter()
        .zip(artists.iter().zip(tags.iter().zip(choices)))
        .map(|(track, (names, (tag, choice)))| {
            if names.is_empty() {
                return None;
            }
            let artist = join(names, separator);
            let tag = (!tag.is_empty()).then(|| join(tag, separator));
            let first_tag = |values: &[String]| tag_values(values).next().map(str::to_owned);
            let sort_artist = if track.join_sort_artist {
                let mut distinct: Vec<&str> = Vec::new();
                for value in tag_values(track.sort_artist) {
                    if !distinct.contains(&value) {
                        distinct.push(value);
                    }
                }
                (!distinct.is_empty()).then(|| distinct.join(", "))
            } else {
                first_tag(track.sort_artist)
            };
            let tag_sort = || {
                tag.as_ref()
                    .and_then(|_| first_tag(track.sort_album_artist))
            };
            let (album_artist, sort_album_artist, rule) = match choice {
                // Its own tag, as it is: the mode is `tags`, the track is a
                // compilation, or its tag names one artist.
                None => (tag.clone(), tag_sort(), tag.as_ref().map(|_| Rule::Tag)),
                Some(Choice {
                    name,
                    rule: Rule::Tag,
                }) => (Some(name), tag_sort(), Some(Rule::Tag)),
                Some(Choice { name, rule }) => {
                    let send = tag.is_some() || name != artist;
                    (send.then_some(name), None, Some(rule))
                }
            };
            Some(Assigned {
                credits: Credits {
                    artist,
                    sort_artist,
                    album_artist,
                    sort_album_artist,
                },
                rule,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
