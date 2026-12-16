//! Apple's public iTunes Search API: artist and song searches, and lookups
//! of artists and of an artist's songs by ID. It needs no account or key.
//! Apple asks for about 20 requests a minute.
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::AppleMusicArtistId;

const SEARCH: &str = "https://itunes.apple.com/search";
const LOOKUP: &str = "https://itunes.apple.com/lookup";
/// Songs per search: enough for the same title on a few albums.
const SEARCH_LIMIT: u32 = 25;
/// Artists per artist search: an exact name's namesakes are among the first.
const ARTIST_LIMIT: u32 = 25;
/// Songs of an artist's song list: the most the service gives.
const SONGS_LIMIT: u32 = 200;
/// About 18 requests a minute, under Apple's 20.
pub(crate) const SPACING: Duration = Duration::from_millis(3300);
/// How long to wait after Apple refuses, before the one more try.
pub(crate) const BACK_OFF: Duration = Duration::from_secs(60);
const TIMEOUT: Duration = Duration::from_secs(20);
/// The largest response read.
const MAX_BODY: u64 = 4 << 20;

/// One result of a song search, with the fields matching reads.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Song {
    #[serde(default)]
    pub(crate) wrapper_type: Option<String>,
    #[serde(default)]
    pub(crate) kind: Option<String>,
    #[serde(default)]
    pub(crate) artist_id: Option<AppleMusicArtistId>,
    #[serde(default)]
    pub(crate) artist_name: String,
    #[serde(default)]
    pub(crate) track_name: String,
    #[serde(default, rename = "trackTimeMillis")]
    pub(crate) track_time_ms: Option<u64>,
}

impl Song {
    pub(crate) fn is_song(&self) -> bool {
        self.wrapper_type.as_deref() == Some("track") && self.kind.as_deref() == Some("song")
    }
}

/// One artist of a lookup or an artist search.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Artist {
    #[serde(default)]
    pub(crate) wrapper_type: Option<String>,
    #[serde(default)]
    pub(crate) artist_id: Option<AppleMusicArtistId>,
    #[serde(default)]
    pub(crate) artist_name: String,
}

#[derive(Deserialize)]
struct Response {
    results: Vec<serde_json::Value>,
}

/// Why a request got no answer: Apple said no (too many requests, or the
/// service is down), or it could not be reached at all.
#[derive(Clone, Debug)]
pub(crate) enum Failure {
    Refused(String),
    Unreachable(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(detail) => write!(f, "Apple Music refused the request: {detail}"),
            Self::Unreachable(detail) => write!(f, "Apple Music could not be reached: {detail}"),
        }
    }
}

/// Where songs and artists are looked up: Apple's service, or a test's.
pub(crate) trait SearchApi {
    /// Songs matching `term`.
    fn search(&mut self, term: &str, country: &str) -> Result<Vec<Song>, Failure>;
    /// The artists with these IDs.
    fn artists(
        &mut self,
        ids: &[AppleMusicArtistId],
        country: &str,
    ) -> Result<Vec<Artist>, Failure>;
    /// Artists whose name matches `name`.
    fn find_artists(&mut self, name: &str, country: &str) -> Result<Vec<Artist>, Failure>;
    /// The songs of the artist with this ID, as the catalogue lists them.
    fn artist_songs(&mut self, id: AppleMusicArtistId, country: &str)
    -> Result<Vec<Song>, Failure>;
}

/// Apple's service over HTTPS, one request at a time; [`super::resolve`]
/// spaces them and pauses after a refusal.
pub(crate) struct AppleMusic {
    agent: ureq::Agent,
}

impl AppleMusic {
    pub(crate) fn new() -> Self {
        let agent = ureq::Agent::config_builder()
            .https_only(true)
            .timeout_global(Some(TIMEOUT))
            .user_agent(concat!("rustunes/", env!("CARGO_PKG_VERSION")))
            .http_status_as_error(false)
            .build()
            .new_agent();
        Self { agent }
    }

    fn get(&mut self, url: &str) -> Result<Vec<u8>, Failure> {
        let response = self
            .agent
            .get(url)
            .header("Accept", "application/json")
            .call()
            .map_err(|e| Failure::Unreachable(e.to_string()))?;
        match response.status().as_u16() {
            200 => response
                .into_body()
                .with_config()
                .limit(MAX_BODY)
                .read_to_vec()
                .map_err(|e| Failure::Unreachable(e.to_string())),
            status => Err(Failure::Refused(format!("HTTP {status}"))),
        }
    }

    fn fetch<T: for<'de> Deserialize<'de>>(
        &mut self,
        url: &str,
        what: &'static str,
    ) -> Result<Vec<T>, Failure> {
        tracing::debug!(%url, "{what}");
        let body = self.get(url)?;
        parse(&body).map_err(|e| Failure::Unreachable(format!("{e:#}")))
    }
}

impl SearchApi for AppleMusic {
    fn search(&mut self, term: &str, country: &str) -> Result<Vec<Song>, Failure> {
        self.fetch(&search_url(term, country), "searching Apple Music")
    }

    fn artists(
        &mut self,
        ids: &[AppleMusicArtistId],
        country: &str,
    ) -> Result<Vec<Artist>, Failure> {
        self.fetch(
            &lookup_url(ids, country),
            "looking artists up on Apple Music",
        )
    }

    fn find_artists(&mut self, name: &str, country: &str) -> Result<Vec<Artist>, Failure> {
        self.fetch(
            &artist_search_url(name, country),
            "searching Apple Music's artists",
        )
    }

    fn artist_songs(
        &mut self,
        id: AppleMusicArtistId,
        country: &str,
    ) -> Result<Vec<Song>, Failure> {
        self.fetch(
            &artist_songs_url(id, country),
            "listing an artist's songs on Apple Music",
        )
    }
}

pub(crate) fn search_url(term: &str, country: &str) -> String {
    format!(
        "{SEARCH}?term={}&country={}&media=music&entity=song&limit={SEARCH_LIMIT}",
        encode(term),
        encode(country)
    )
}

pub(crate) fn artist_search_url(name: &str, country: &str) -> String {
    format!(
        "{SEARCH}?term={}&country={}&media=music&entity=musicArtist&limit={ARTIST_LIMIT}",
        encode(name),
        encode(country)
    )
}

pub(crate) fn artist_songs_url(id: AppleMusicArtistId, country: &str) -> String {
    format!(
        "{LOOKUP}?id={id}&country={}&entity=song&limit={SONGS_LIMIT}",
        encode(country)
    )
}

pub(crate) fn lookup_url(ids: &[AppleMusicArtistId], country: &str) -> String {
    let ids: Vec<String> = ids.iter().map(AppleMusicArtistId::to_string).collect();
    format!("{LOOKUP}?id={}&country={}", ids.join(","), encode(country))
}

/// The query encoding Apple's documentation gives: letters, digits and
/// `.`, `-`, `_`, `*` stay, a space becomes `+`, and every other byte is
/// percent-encoded.
fn encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len() * 3);
    for byte in text.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-' | b'_' | b'*' => {
                encoded.push(byte as char)
            }
            b' ' => encoded.push('+'),
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

/// The results of a response; a result of another shape is skipped.
pub(crate) fn parse<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<Vec<T>> {
    let response: Response =
        serde_json::from_slice(body).context("reading Apple Music's answer")?;
    Ok(response
        .results
        .into_iter()
        .filter_map(|result| serde_json::from_value(result).ok())
        .collect())
}

/// A two-letter store country, lower-cased.
pub(crate) fn country(code: &str) -> Result<String> {
    let code = code.trim().to_ascii_lowercase();
    if code.len() != 2 || !code.bytes().all(|b| b.is_ascii_lowercase()) {
        bail!("{code:?} is not a two-letter country code such as us or de");
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_are_encoded_as_apple_documents() {
        assert_eq!(
            search_url("The Lanterns Paper Boats", "de"),
            "https://itunes.apple.com/search?term=The+Lanterns+Paper+Boats&country=de&media=music&entity=song&limit=25"
        );
        assert_eq!(
            encode("Ωμέγα & Co./x*y_z-1"),
            "%CE%A9%CE%BC%CE%AD%CE%B3%CE%B1+%26+Co.%2Fx*y_z-1"
        );
        assert_eq!(
            lookup_url(
                &[
                    AppleMusicArtistId::new(11).unwrap(),
                    AppleMusicArtistId::new(22).unwrap(),
                ],
                "us"
            ),
            "https://itunes.apple.com/lookup?id=11,22&country=us"
        );
    }

    #[test]
    fn results_of_other_shapes_are_skipped() {
        let body = br#"{"resultCount":3,"results":[
            {"wrapperType":"track","kind":"song","artistId":11,"artistName":"The Lanterns","trackName":"Paper Boats","trackTimeMillis":200000,"collectionName":"Harbour"},
            {"wrapperType":"track","kind":"song","artistId":"not a number"},
            {"wrapperType":"collection","artistId":11,"artistName":"The Lanterns"}
        ]}"#;
        let songs: Vec<Song> = parse(body).unwrap();
        assert_eq!(songs.len(), 2);
        assert!(songs[0].is_song());
        assert_eq!(songs[0].artist_id, AppleMusicArtistId::new(11));
        assert_eq!(songs[0].track_time_ms, Some(200_000));
        assert!(!songs[1].is_song());
        let artists: Vec<Artist> = parse(
            br#"{"resultCount":1,"results":[{"wrapperType":"artist","artistType":"Artist","artistName":"The Lanterns","artistId":11}]}"#,
        )
        .unwrap();
        assert_eq!(artists[0].artist_id, AppleMusicArtistId::new(11));
        assert!(parse::<Song>(b"<html>").is_err());
    }

    #[test]
    fn countries_are_two_letters() {
        assert_eq!(country(" DE ").unwrap(), "de");
        assert!(country("gre").is_err());
        assert!(country("g1").is_err());
    }

    #[test]
    fn client_refuses_plain_http() {
        let mut client = AppleMusic::new();
        let error = client
            .get("http://127.0.0.1:9/search")
            .unwrap_err()
            .to_string();
        assert!(
            error.to_ascii_lowercase().contains("https"),
            "expected HTTPS-only refusal, got: {error}"
        );
    }
}
