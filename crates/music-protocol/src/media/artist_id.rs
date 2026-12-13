//! An Apple Music artist ID in an MP4 file: the `atID` atom of the movie's
//! `moov/udta/meta/ilst` tags. iTunes and Apple's Windows host read it and
//! send it to the phone as the track's `store_info.artist_id`.
//!
//! [`insert`] adds one to a file that has none by inserting a single atom at
//! the end of `ilst`: the four containers around it grow by its size, and
//! when the audio follows the tags, every chunk offset after it moves by the
//! same amount. No other byte changes, which [`insert`] checks by undoing
//! the edit and comparing with the original.
use std::{
    fmt, fs,
    io::{Read, Seek, SeekFrom},
    path::Path,
    str::FromStr,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// An Apple Music artist ID, checked once: from 1 to the largest value the
/// phone's signed 64-bit `store_id` holds. In JSON it is serialized as a
/// string; a JSON number is also accepted when reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AppleMusicArtistId(u64);

impl AppleMusicArtistId {
    /// `id`, when it is in `1..=i64::MAX`.
    pub fn new(id: u64) -> Option<Self> {
        (1..=i64::MAX as u64).contains(&id).then_some(Self(id))
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for AppleMusicArtistId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for AppleMusicArtistId {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        text.parse::<u64>()
            .ok()
            .and_then(Self::new)
            .ok_or_else(|| anyhow::anyhow!("{text:?} is not an Apple Music artist ID"))
    }
}

impl Serialize for AppleMusicArtistId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for AppleMusicArtistId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Written {
            Text(String),
            Number(u64),
        }
        match Written::deserialize(deserializer)? {
            Written::Text(text) => text.parse().map_err(de::Error::custom),
            Written::Number(id) => Self::new(id)
                .ok_or_else(|| de::Error::custom(format!("{id} is not an Apple Music artist ID"))),
        }
    }
}

/// The largest file read: the bound of the other MP4 readers.
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// `atID` with one `data` atom holding a 32-bit big-endian integer.
const ATOM_BYTES: usize = 28;
/// The `data` type of a big-endian signed integer, as iTunes writes `atID`.
const SIGNED_INTEGER: u32 = 21;
const CONTAINERS: [[u8; 4]; 4] = [*b"moov", *b"udta", *b"meta", *b"ilst"];

#[derive(Clone, Copy, Debug)]
struct Atom {
    kind: [u8; 4],
    /// Where its header starts.
    start: usize,
    /// Where its children or payload start.
    body: usize,
    end: usize,
    /// Its size field is the 64-bit one.
    large: bool,
}

fn atoms(bytes: &[u8], mut at: usize, end: usize) -> Result<Vec<Atom>> {
    let mut found = Vec::new();
    while at < end {
        ensure!(found.len() < 4096, "too many MP4 atoms");
        ensure!(end - at >= 8, "truncated MP4 atom header");
        let short = u32::from_be_bytes(bytes[at..at + 4].try_into()?);
        let kind: [u8; 4] = bytes[at + 4..at + 8].try_into()?;
        let (size, header, large) = match short {
            0 => (end - at, 8, false),
            1 => {
                ensure!(end - at >= 16, "truncated MP4 atom header");
                let size = u64::from_be_bytes(bytes[at + 8..at + 16].try_into()?);
                (usize::try_from(size)?, 16, true)
            }
            size => (size as usize, 8, false),
        };
        ensure!(
            size >= header && size <= end - at,
            "an MP4 atom escapes its parent"
        );
        found.push(Atom {
            kind,
            start: at,
            body: at + header,
            end: at + size,
            large,
        });
        at += size;
    }
    Ok(found)
}

fn only(level: &[Atom], kind: [u8; 4]) -> Result<Option<Atom>> {
    let mut matches = level.iter().filter(|a| a.kind == kind);
    let first = matches.next().copied();
    ensure!(
        matches.next().is_none(),
        "several {} atoms",
        kind.escape_ascii()
    );
    Ok(first)
}

/// The `moov`, `udta`, `meta` and `ilst` atoms, outermost first, or `None`
/// when the file has no tags.
fn tag_path(bytes: &[u8]) -> Result<Option<[Atom; 4]>> {
    let mut level = atoms(bytes, 0, bytes.len())?;
    let mut path = Vec::with_capacity(4);
    for kind in CONTAINERS {
        let Some(atom) = only(&level, kind)? else {
            return Ok(None);
        };
        // `meta` is a full atom: version and flags precede its children.
        let skip = if kind == *b"meta" { 4 } else { 0 };
        ensure!(atom.end - atom.body >= skip, "truncated meta atom");
        level = atoms(bytes, atom.body + skip, atom.end)?;
        path.push(atom);
    }
    Ok(Some(path.try_into().expect("four containers")))
}

/// What reading an MP4 file's `atID` atom found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    /// The file has no `atID` atom.
    Absent,
    /// The file has an `atID` atom holding a valid Apple Music artist ID.
    Id(AppleMusicArtistId),
    /// The file has an `atID` atom holding `0` (unset).
    Zero,
}

impl Tag {
    /// The valid artist ID, if the file carries one.
    pub fn id(self) -> Option<AppleMusicArtistId> {
        match self {
            Self::Id(id) => Some(id),
            Self::Absent | Self::Zero => None,
        }
    }
}

/// The `atID` atom state in `bytes`, an MP4 file.
pub fn parse_tag(bytes: &[u8]) -> Result<Tag> {
    let Some([.., ilst]) = tag_path(bytes)? else {
        return Ok(Tag::Absent);
    };
    let tags = atoms(bytes, ilst.body, ilst.end)?;
    let Some(atom) = only(&tags, *b"atID")? else {
        return Ok(Tag::Absent);
    };
    let values = atoms(bytes, atom.body, atom.end)?;
    ensure!(
        values.len() == 1 && values[0].kind == *b"data",
        "the artist ID atom holds no single data atom"
    );
    let data = &bytes[values[0].body..values[0].end];
    ensure!(data.len() > 8, "the artist ID atom is empty");
    let kind = u32::from_be_bytes(data[..4].try_into()?) & 0x00ff_ffff;
    let value = &data[8..];
    // iTunes writes a 32-bit signed integer; IDs past 2^31 then read as
    // negative, so the bytes are taken as unsigned.
    ensure!(
        matches!(kind, 0 | 21 | 22) && (1..=8).contains(&value.len()),
        "the artist ID atom is not an integer"
    );
    let id = value.iter().fold(0u64, |n, b| n << 8 | u64::from(*b));
    if id == 0 {
        return Ok(Tag::Zero);
    }
    let id = AppleMusicArtistId::new(id).context("the artist ID atom is out of range")?;
    Ok(Tag::Id(id))
}

/// The artist ID in `bytes`, an MP4 file, if it has one.
pub fn parse(bytes: &[u8]) -> Result<Option<AppleMusicArtistId>> {
    Ok(parse_tag(bytes)?.id())
}

/// The `atID` atom state of the MP4 file at `path`. Only the top atoms'
/// headers and the `moov` atom are read.
pub fn read_tag(path: &Path) -> Result<Tag> {
    let metadata = fs::symlink_metadata(path).context("reading the file's details")?;
    ensure!(
        metadata.file_type().is_file(),
        "not a regular file (a symlink or something else)"
    );
    let size = metadata.len();
    ensure!(
        (1..=MAX_FILE_BYTES).contains(&size),
        "the file is empty or larger than {MAX_FILE_BYTES} bytes"
    );
    let mut file = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut at = 0u64;
    let mut moov = None;
    let mut count = 0;
    while at < size {
        count += 1;
        ensure!(count <= 4096, "too many MP4 atoms");
        ensure!(size - at >= 8, "truncated MP4 atom header");
        let mut head = [0; 16];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut head[..8])?;
        let short = u32::from_be_bytes(head[..4].try_into()?);
        let (header, length) = match short {
            0 => (8u64, size - at),
            1 => {
                ensure!(size - at >= 16, "truncated MP4 atom header");
                file.read_exact(&mut head[8..])?;
                (16u64, u64::from_be_bytes(head[8..].try_into()?))
            }
            length => (8u64, u64::from(length)),
        };
        ensure!(
            length >= header && length <= size - at,
            "an MP4 atom escapes the file"
        );
        if head[4..8] == *b"moov" {
            ensure!(moov.is_none(), "several moov atoms");
            moov = Some((at, length));
        }
        at += length;
    }
    let Some((start, length)) = moov else {
        return Ok(Tag::Absent);
    };
    let mut bytes = vec![0; usize::try_from(length)?];
    file.seek(SeekFrom::Start(start))?;
    file.read_exact(&mut bytes)?;
    parse_tag(&bytes)
}

/// The artist ID of the MP4 file at `path`, if it has one. Only the top
/// atoms' headers and the `moov` atom are read.
pub fn read(path: &Path) -> Result<Option<AppleMusicArtistId>> {
    Ok(read_tag(path)?.id())
}

/// Every chunk offset table of every track: `stco` (32-bit) and `co64`.
fn chunk_offsets(bytes: &[u8], moov: Atom) -> Result<Vec<Atom>> {
    let mut tables = Vec::new();
    for trak in atoms(bytes, moov.body, moov.end)?
        .into_iter()
        .filter(|a| a.kind == *b"trak")
    {
        let mut level = atoms(bytes, trak.body, trak.end)?;
        for kind in [*b"mdia", *b"minf", *b"stbl"] {
            let atom = only(&level, kind)?
                .with_context(|| format!("a track has no {} atom", kind.escape_ascii()))?;
            level = atoms(bytes, atom.body, atom.end)?;
        }
        tables.extend(
            level
                .into_iter()
                .filter(|a| a.kind == *b"stco" || a.kind == *b"co64"),
        );
    }
    Ok(tables)
}

/// Add `delta` to every chunk offset at or after `from` (negative to undo).
fn shift_offsets(bytes: &mut [u8], tables: &[Atom], from: u64, delta: i64) -> Result<()> {
    for table in tables {
        let width = if table.kind == *b"co64" { 8 } else { 4 };
        ensure!(table.end - table.body >= 8, "truncated chunk offset table");
        let count = u32::from_be_bytes(bytes[table.body + 4..table.body + 8].try_into()?) as usize;
        let entries = table.body + 8;
        ensure!(
            count
                .checked_mul(width)
                .is_some_and(|n| n == table.end - entries),
            "a chunk offset table's size does not match its count"
        );
        for i in 0..count {
            let at = entries + i * width;
            let offset = if width == 8 {
                u64::from_be_bytes(bytes[at..at + 8].try_into()?)
            } else {
                u64::from(u32::from_be_bytes(bytes[at..at + 4].try_into()?))
            };
            if offset < from {
                continue;
            }
            let moved = offset
                .checked_add_signed(delta)
                .context("a chunk offset moves out of range")?;
            if width == 8 {
                bytes[at..at + 8].copy_from_slice(&moved.to_be_bytes());
            } else {
                let moved = u32::try_from(moved)
                    .context("a chunk offset no longer fits its 32-bit table")?;
                bytes[at..at + 4].copy_from_slice(&moved.to_be_bytes());
            }
        }
    }
    Ok(())
}

/// Grow (or, negative, shrink) each container's size field by `delta`.
fn resize(bytes: &mut [u8], containers: &[Atom], delta: i64) -> Result<()> {
    for atom in containers {
        if atom.large {
            let at = atom.start + 8;
            let size = u64::from_be_bytes(bytes[at..at + 8].try_into()?)
                .checked_add_signed(delta)
                .context("an atom size out of range")?;
            bytes[at..at + 8].copy_from_slice(&size.to_be_bytes());
        } else {
            let size = u32::from_be_bytes(bytes[atom.start..atom.start + 4].try_into()?);
            ensure!(size != 0, "an open-ended tag container");
            let size = u32::try_from(
                u64::from(size)
                    .checked_add_signed(delta)
                    .context("an atom size out of range")?,
            )
            .context("a tag container grows past 4 GiB")?;
            bytes[atom.start..atom.start + 4].copy_from_slice(&size.to_be_bytes());
        }
    }
    Ok(())
}

/// `bytes`, an MP4 file without an artist ID, with `id` added as its `atID`.
/// Refuses a file with an ID already, without tags, with fragments, or with
/// an ID past 32 bits (the atom's width).
pub fn insert(bytes: &[u8], id: AppleMusicArtistId) -> Result<Vec<u8>> {
    let raw = u32::try_from(id.get()).context("the artist ID does not fit the 32-bit atID atom")?;
    let top = atoms(bytes, 0, bytes.len())?;
    ensure!(
        !top.iter().any(|a| a.kind == *b"moof"),
        "a fragmented MP4 file is not edited"
    );
    let containers = tag_path(bytes)?.context("the file has no tags to add the artist ID to")?;
    let ilst = containers[3];
    ensure!(
        !atoms(bytes, ilst.body, ilst.end)?
            .iter()
            .any(|a| a.kind == *b"atID"),
        "the file has an artist ID already"
    );
    let at = ilst.end;
    let delta = ATOM_BYTES as i64;

    let mut atom = Vec::with_capacity(ATOM_BYTES);
    atom.extend((ATOM_BYTES as u32).to_be_bytes());
    atom.extend(b"atID");
    atom.extend(((ATOM_BYTES - 8) as u32).to_be_bytes());
    atom.extend(b"data");
    atom.extend(SIGNED_INTEGER.to_be_bytes());
    atom.extend(0u32.to_be_bytes());
    atom.extend(raw.to_be_bytes());

    let mut edited = Vec::with_capacity(bytes.len() + ATOM_BYTES);
    edited.extend(&bytes[..at]);
    edited.extend(&atom);
    edited.extend(&bytes[at..]);
    resize(&mut edited, &containers, delta)?;
    // Locate chunk offset tables in `edited` after resizing, since `udta` may
    // precede `trak` inside `moov` and shift the tables forward by `delta`.
    let edited_path = tag_path(&edited)?.context("the edited file lost its tags")?;
    let edited_tables = chunk_offsets(&edited, edited_path[0])?;
    shift_offsets(&mut edited, &edited_tables, at as u64, delta)?;

    // The edit undone must give back the original byte for byte, and the
    // edited file must read back with this ID.
    let mut undone = edited.clone();
    shift_offsets(
        &mut undone,
        &edited_tables,
        (at + ATOM_BYTES) as u64,
        -delta,
    )?;
    resize(&mut undone, &edited_path, -delta)?;
    undone.drain(at..at + ATOM_BYTES);
    if undone != bytes {
        bail!("adding the artist ID would change more than its own atom");
    }
    verify_preserved(bytes, &edited, id)?;
    Ok(edited)
}

#[derive(PartialEq, Eq)]
enum AudioState {
    Mp4 {
        encoded_sha256: [u8; 32],
        stream: crate::media::container::Stream,
    },
    Alac(crate::media::fingerprint::EncodedAlac),
}

fn read_audio(bytes: &[u8]) -> Result<AudioState> {
    let size = bytes.len() as u64;
    let mut cursor = std::io::Cursor::new(bytes);
    if let Some(layout) = crate::media::container::mp4::inspect(&mut cursor, size)? {
        return Ok(AudioState::Mp4 {
            encoded_sha256: layout.encoded.sha256(),
            stream: layout.stream,
        });
    }
    cursor.set_position(0);
    let alac = crate::media::fingerprint::inspect(&mut cursor, size)?;
    Ok(AudioState::Alac(alac.audio))
}

/// Check that `edited` reads back `id` while keeping `original`'s encoded
/// audio and projected standard tags unchanged.
fn verify_preserved(original: &[u8], edited: &[u8], id: AppleMusicArtistId) -> Result<()> {
    ensure!(
        parse(edited)? == Some(id),
        "the edited file does not read back the artist ID"
    );
    let before_audio = read_audio(original).context("reading original audio before editing")?;
    let after_audio = read_audio(edited).context("reading edited audio after adding artist ID")?;
    ensure!(
        before_audio == after_audio,
        "adding the artist ID changed the file's encoded audio"
    );
    let (before_tags, _) = crate::media::metadata::mp4_tags(&mut std::io::Cursor::new(original))
        .context("reading original tags before editing")?;
    let (after_tags, _) = crate::media::metadata::mp4_tags(&mut std::io::Cursor::new(edited))
        .context("reading edited tags after adding artist ID")?;
    ensure!(
        before_tags == after_tags,
        "adding the artist ID changed the file's tags"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name),
        )
        .unwrap()
    }

    /// The fixture with its `moov` before `mdat`, as a "fast start" file
    /// has it, its chunk offsets moved to match.
    fn fast_start(bytes: &[u8]) -> Vec<u8> {
        let top = atoms(bytes, 0, bytes.len()).unwrap();
        let moov = *top.iter().find(|a| a.kind == *b"moov").unwrap();
        let mdat = *top.iter().find(|a| a.kind == *b"mdat").unwrap();
        assert!(mdat.end <= moov.start);
        let mut out = bytes[..mdat.start].to_vec();
        let mut moved = bytes[moov.start..moov.end].to_vec();
        let shift = (moov.end - moov.start) as i64;
        let local = atoms(&moved, 0, moved.len()).unwrap()[0];
        let tables = chunk_offsets(&moved, local).unwrap();
        shift_offsets(&mut moved, &tables, mdat.start as u64, shift).unwrap();
        out.extend(moved);
        out.extend(&bytes[mdat.start..mdat.end]);
        out.extend(&bytes[mdat.end..moov.start]);
        out.extend(&bytes[moov.end..]);
        out
    }

    fn on_disk(bytes: &[u8], name: &str) -> (std::path::PathBuf, tempfile_free::Dir) {
        let dir = tempfile_free::Dir::new();
        let path = dir.0.join(name);
        fs::write(&path, bytes).unwrap();
        (path, dir)
    }

    mod tempfile_free {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                use std::sync::atomic::{AtomicU32, Ordering};
                static N: AtomicU32 = AtomicU32::new(0);
                let path = std::env::temp_dir().join(format!(
                    "music-protocol-artist-id-{}-{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    /// The fixture with its `udta` atom placed before `trak` inside `moov`
    /// (valid ISO BMFF).
    fn udta_before_trak(bytes: &[u8]) -> Vec<u8> {
        let top = atoms(bytes, 0, bytes.len()).unwrap();
        let moov = *top.iter().find(|a| a.kind == *b"moov").unwrap();
        let children = atoms(bytes, moov.body, moov.end).unwrap();
        let udta = *children.iter().find(|a| a.kind == *b"udta").unwrap();
        let first_trak = *children.iter().find(|a| a.kind == *b"trak").unwrap();
        assert!(first_trak.end <= udta.start);
        let mut out = Vec::with_capacity(bytes.len());
        out.extend(&bytes[..first_trak.start]);
        out.extend(&bytes[udta.start..udta.end]);
        out.extend(&bytes[first_trak.start..udta.start]);
        out.extend(&bytes[udta.end..]);
        out
    }

    fn id(n: u64) -> AppleMusicArtistId {
        AppleMusicArtistId::new(n).unwrap()
    }

    #[test]
    fn an_id_is_a_string_in_json_and_reads_from_a_number_too() {
        let max = AppleMusicArtistId::new(i64::MAX as u64).unwrap();
        assert_eq!(
            serde_json::to_value(max).unwrap(),
            serde_json::json!("9223372036854775807")
        );
        for written in [serde_json::json!("123"), serde_json::json!(123)] {
            let read: AppleMusicArtistId = serde_json::from_value(written).unwrap();
            assert_eq!(read.get(), 123);
        }
        for refused in [
            serde_json::json!(0),
            serde_json::json!("0"),
            serde_json::json!(-1),
            serde_json::json!(i64::MAX as u64 + 1),
            serde_json::json!("12a"),
            serde_json::json!(1.5),
        ] {
            assert!(
                serde_json::from_value::<AppleMusicArtistId>(refused.clone()).is_err(),
                "{refused}"
            );
        }
        assert_eq!(" 7".trim().parse::<AppleMusicArtistId>().unwrap().get(), 7);
        assert!("".parse::<AppleMusicArtistId>().is_err());
    }

    #[test]
    fn an_added_id_succeeds_when_udta_precedes_trak() {
        for original in [
            udta_before_trak(&fixture("tone-alac.m4a")),
            udta_before_trak(&fast_start(&fixture("tone-alac.m4a"))),
        ] {
            let edited = insert(&original, id(42)).unwrap();
            assert_eq!(parse(&edited).unwrap(), Some(id(42)));
            let (before, _a) = on_disk(&original, "before.m4a");
            let (after, _b) = on_disk(&edited, "after.m4a");
            let audio = |p: &Path| crate::media::fingerprint::read(p).unwrap().audio;
            assert!(audio(&before) == audio(&after));
        }
        for original in [
            udta_before_trak(&fixture("tone-aac.m4a")),
            udta_before_trak(&fast_start(&fixture("tone-aac.m4a"))),
        ] {
            let edited = insert(&original, id(42)).unwrap();
            assert_eq!(parse(&edited).unwrap(), Some(id(42)));
            let identity = |bytes: &[u8]| {
                let mut cursor = std::io::Cursor::new(bytes);
                crate::media::container::mp4::inspect(&mut cursor, bytes.len() as u64)
                    .unwrap()
                    .unwrap()
                    .encoded
                    .sha256()
            };
            assert_eq!(identity(&original), identity(&edited));
        }
    }

    #[test]
    fn an_added_id_reads_back_and_leaves_the_alac_audio_and_tags_alone() {
        for original in [
            fixture("tone-alac.m4a"),
            fast_start(&fixture("tone-alac.m4a")),
        ] {
            assert_eq!(parse(&original).unwrap(), None);
            let edited = insert(&original, id(2_400_000_000)).unwrap();
            assert_eq!(edited.len(), original.len() + ATOM_BYTES);
            assert_eq!(parse(&edited).unwrap(), Some(id(2_400_000_000)));
            let (before, _a) = on_disk(&original, "before.m4a");
            let (after, _b) = on_disk(&edited, "after.m4a");
            assert_eq!(read(&after).unwrap(), Some(id(2_400_000_000)));
            let audio = |p: &Path| crate::media::fingerprint::read(p).unwrap().audio;
            assert!(audio(&before) == audio(&after));
            let old = crate::media::metadata::read(&before).unwrap();
            let new = crate::media::metadata::read(&after).unwrap();
            assert_eq!(old.projected().unwrap(), new.projected().unwrap());
            assert_eq!(old.timing, new.timing);
            // An ID once there is not replaced.
            let error = insert(&edited, id(7)).unwrap_err().to_string();
            assert!(error.contains("already"), "{error}");
        }
    }

    #[test]
    fn an_added_id_leaves_the_aac_audio_and_tags_alone() {
        for original in [
            fixture("tone-aac.m4a"),
            fast_start(&fixture("tone-aac.m4a")),
        ] {
            let edited = insert(&original, id(11)).unwrap();
            let identity = |bytes: &[u8]| {
                let mut cursor = std::io::Cursor::new(bytes);
                crate::media::container::mp4::inspect(&mut cursor, bytes.len() as u64)
                    .unwrap()
                    .unwrap()
                    .encoded
                    .sha256()
            };
            assert_eq!(identity(&original), identity(&edited));
            let tags = |bytes: &[u8]| {
                crate::media::metadata::mp4_tags(&mut std::io::Cursor::new(bytes))
                    .unwrap()
                    .0
            };
            assert_eq!(tags(&original), tags(&edited));
        }
    }

    #[test]
    fn ids_are_read_as_itunes_writes_them() {
        let with = |payload: &[u8], kind: u32| {
            let original = fixture("tone-alac.m4a");
            let mut edited = insert(&original, id(1)).unwrap();
            // Rewrite the value in place: same size only.
            let at = edited.windows(4).position(|w| w == b"atID").unwrap();
            edited[at + 12..at + 16].copy_from_slice(&kind.to_be_bytes());
            edited[at + 20..at + 24].copy_from_slice(payload);
            parse(&edited)
        };
        // A 32-bit ID past 2^31 is the same ID, whatever its sign bit says.
        assert_eq!(
            with(&2_400_000_000u32.to_be_bytes(), 21).unwrap(),
            Some(id(2_400_000_000))
        );
        assert_eq!(with(&[0, 0, 0, 0], 21).unwrap(), None);
        assert!(with(b"text", 1).is_err());

        // An existing atID atom holding 0 is distinguished from absence and
        // still refused upfront instead of appending a duplicate atom.
        let original = fixture("tone-alac.m4a");
        assert_eq!(parse_tag(&original).unwrap(), Tag::Absent);
        let mut zero_atid = insert(&original, id(1)).unwrap();
        assert_eq!(parse_tag(&zero_atid).unwrap(), Tag::Id(id(1)));
        let at = zero_atid.windows(4).position(|w| w == b"atID").unwrap();
        zero_atid[at + 20..at + 24].copy_from_slice(&[0, 0, 0, 0]);
        assert_eq!(parse_tag(&zero_atid).unwrap(), Tag::Zero);
        assert_eq!(parse(&zero_atid).unwrap(), None);
        let (path, _dir) = on_disk(&zero_atid, "zero.m4a");
        assert_eq!(read_tag(&path).unwrap(), Tag::Zero);
        let error = insert(&zero_atid, id(7)).unwrap_err().to_string();
        assert!(error.contains("already"), "{error}");
    }

    #[test]
    fn files_that_cannot_take_an_id_are_refused() {
        let original = fixture("tone-alac.m4a");
        assert!(AppleMusicArtistId::new(0).is_none());
        assert!(insert(&original, id(1 << 32)).is_err());
        // No tags: nothing to add the ID to.
        let top = atoms(&original, 0, original.len()).unwrap();
        let moov = top.iter().find(|a| a.kind == *b"moov").unwrap();
        let udta = atoms(&original, moov.body, moov.end)
            .unwrap()
            .into_iter()
            .find(|a| a.kind == *b"udta")
            .unwrap();
        let mut bare = original.clone();
        bare.drain(udta.start..udta.end);
        let size = (moov.end - moov.start - (udta.end - udta.start)) as u32;
        bare[moov.start..moov.start + 4].copy_from_slice(&size.to_be_bytes());
        assert_eq!(parse(&bare).unwrap(), None);
        let error = insert(&bare, id(5)).unwrap_err().to_string();
        assert!(error.contains("no tags"), "{error}");
        assert!(parse(b"not an mp4 file").is_err());
    }

    #[test]
    fn runtime_readback_catches_changed_audio_or_tags() {
        for name in ["tone-alac.m4a", "tone-aac.m4a"] {
            let original = fixture(name);
            let edited = insert(&original, id(99)).unwrap();
            verify_preserved(&original, &edited, id(99)).unwrap();

            // Mutating a byte inside mdat changes the encoded audio hash.
            let top = atoms(&edited, 0, edited.len()).unwrap();
            let mdat = top.iter().find(|a| a.kind == *b"mdat").unwrap();
            let mut bad_audio = edited.clone();
            bad_audio[mdat.body] ^= 0xff;
            let error = verify_preserved(&original, &bad_audio, id(99))
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("encoded audio"),
                "{name}: expected encoded audio mismatch, got: {error}"
            );

            // Mutating a text tag inside ilst changes the projected tags.
            let mut bad_tags = edited.clone();
            let pos = bad_tags
                .windows(4)
                .position(|w| w == b"\xa9nam")
                .expect("fixture has a title atom");
            // ©nam -> [4 size][4 '©nam'][4 data_size][4 'data'][4 type][4 locale][text...]
            let text_at = pos + 4 + 16;
            bad_tags[text_at] ^= 0x01;
            let error = verify_preserved(&original, &bad_tags, id(99))
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("tags"),
                "{name}: expected tag mismatch, got: {error}"
            );
        }

        // `insert` itself refuses a file whose encoded audio cannot be read back.
        let mut corrupt = fixture("tone-alac.m4a");
        let top = atoms(&corrupt, 0, corrupt.len()).unwrap();
        let mdat = top.iter().find(|a| a.kind == *b"mdat").unwrap();
        // Zero out mdat payload by turning its header into an empty free box while
        // keeping moov/udta/meta/ilst intact.
        corrupt[mdat.start + 4..mdat.start + 8].copy_from_slice(b"free");
        let error = insert(&corrupt, id(99)).unwrap_err().to_string();
        assert!(
            error.contains("reading original audio"),
            "expected runtime audio readback failure, got: {error}"
        );
    }

    #[test]
    fn read_rejects_64_bit_top_level_atom_shorter_than_header() {
        let tagged = insert(&fixture("tone-alac.m4a"), id(42)).unwrap();
        let top = atoms(&tagged, 0, tagged.len()).unwrap();
        let moov = top.iter().find(|a| a.kind == *b"moov").unwrap();
        let moov_bytes = &tagged[moov.start..moov.end];

        // A valid 16-byte empty 64-bit top-level atom before moov reads cleanly.
        let mut valid = Vec::new();
        valid.extend(1u32.to_be_bytes());
        valid.extend(b"free");
        valid.extend(16u64.to_be_bytes());
        valid.extend(moov_bytes);
        let (path, _dir) = on_disk(&valid, "valid-64bit.m4a");
        assert_eq!(read(&path).unwrap(), Some(id(42)));

        // A 64-bit top-level atom claiming length in 8..16 must be rejected
        // rather than stepping into its own 64-bit size field and skipping moov.
        for bad_len in [8u64, 12, 15] {
            let mut malformed = Vec::new();
            malformed.extend(1u32.to_be_bytes());
            malformed.extend(b"free");
            malformed.extend(bad_len.to_be_bytes());
            malformed.extend(moov_bytes);
            let (path, _dir) = on_disk(&malformed, &format!("bad-64bit-{bad_len}.m4a"));
            assert!(
                read(&path).is_err(),
                "64-bit top-level atom with length {bad_len} should be rejected"
            );
        }
    }
}
