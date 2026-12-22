//! This host's settings: the library directory `sync` mirrors and `push` and
//! `pull` default to, whether new FLACs are sent as ALAC, whether album
//! artists are linked to Apple Music, where album artists come from, and the
//! text placed between artists. They live in
//! `XDG_CONFIG_HOME/rustunes/config.json` (`~/.config/rustunes/config.json`):
//!
//! ```json
//! {"library": "/music", "convert_flac": true, "link_artists": true,
//!  "store_country": "de", "artist_links": {"Some Artist": "123", "Other": "none"},
//!  "album_artist": "tags", "artist_separator": " & "}
//! ```
//!
//! A setting that is absent has its default. Keys this version does not know
//! are kept when it rewrites the file, and ignored otherwise, so a file
//! written by another version still reads. A setting this version cannot use
//! is refused where it is used, never when the file is read, so the command
//! that replaces it still runs.
use std::{
    fs::{self, OpenOptions},
    io::{IsTerminal, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::engine::planning::artist_links::{self, AppleMusicArtistId, Override};
use crate::engine::planning::artists::{self, AlbumArtistMode};

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Settings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    library: Option<Value>,
    /// `true` or `false`, as written; absent means `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    convert_flac: Option<Value>,
    /// `true` or `false`, as written; absent means `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    link_artists: Option<Value>,
    /// Two letters; absent means `us`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    store_country: Option<Value>,
    /// Album artist name to an Apple Music artist ID, or `"none"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    artist_links: Option<Value>,
    /// `shared` or `tags`, as written; absent means `shared`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    album_artist: Option<Value>,
    /// The separator text, as written; absent means
    /// `artists::DEFAULT_SEPARATOR`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    artist_separator: Option<Value>,
    #[serde(flatten)]
    other: Map<String, Value>,
}

/// An on/off setting: absent is off. `file` names the settings file in an
/// error, and `name` the setting as `rustunes config` spells it.
fn switch(value: &Option<Value>, name: &str, file: &Path) -> Result<bool> {
    match value {
        None => Ok(false),
        Some(Value::Bool(on)) => Ok(*on),
        Some(value) => bail!(
            "the {name} setting in {} is {value}, which this version cannot use; set it with `rustunes config {name} on` or `rustunes config {name} off`",
            file.display()
        ),
    }
}

impl Settings {
    /// The library directory, when set; a value this version cannot use is
    /// refused where it is used so `config library DIR` and unrelated commands
    /// still run.
    fn library(&self, file: &Path) -> Result<Option<PathBuf>> {
        match &self.library {
            None => Ok(None),
            Some(Value::String(path)) if !path.is_empty() => Ok(Some(PathBuf::from(path))),
            Some(value) => bail!(
                "the library setting in {} is {value}, which this version cannot use; set it with `rustunes config library DIR`",
                file.display()
            ),
        }
    }

    /// Whether `sync`, `push` and `plan` send each new FLAC as an ALAC
    /// converted from it.
    fn convert_flac(&self, file: &Path) -> Result<bool> {
        switch(&self.convert_flac, "convert-flac", file)
    }

    fn link_artists(&self, file: &Path) -> Result<bool> {
        switch(&self.link_artists, "link-artists", file)
    }

    fn store_country(&self, file: &Path) -> Result<String> {
        match &self.store_country {
            None => Ok(DEFAULT_COUNTRY.into()),
            Some(Value::String(code)) => artist_links::country(code),
            Some(value) => Err(anyhow::anyhow!("{value} is not a country code")),
        }
        .with_context(|| {
            format!(
                "the store-country setting in {} cannot be used; set it with `rustunes config store-country us` (or your store's two letters)",
                file.display()
            )
        })
    }

    /// The album artists set by hand, in the file's order, for a run that
    /// links artists: an entry this version cannot use refuses the run,
    /// naming the command that replaces it.
    fn overrides(&self, file: &Path) -> Result<Vec<(String, Override)>> {
        let refuse = |name: &str| {
            anyhow::anyhow!(
                "the artist-links setting in {} cannot be used; set the artist with `rustunes config artist-link {name:?} ID|none|auto`",
                file.display()
            )
        };
        let entries = match &self.artist_links {
            None => return Ok(Vec::new()),
            Some(Value::Object(entries)) => entries,
            Some(_) => return Err(refuse("NAME")),
        };
        entries
            .iter()
            .map(|(name, value)| {
                Ok((
                    name.clone(),
                    parse_override(value).ok_or_else(|| refuse(name))?,
                ))
            })
            .collect()
    }

    /// Where album artists come from; `file` names the settings file in an
    /// error.
    fn album_artist(&self, file: &Path) -> Result<AlbumArtistMode> {
        let Some(value) = &self.album_artist else {
            return Ok(AlbumArtistMode::default());
        };
        AlbumArtistMode::deserialize(value).map_err(|_| {
            anyhow!(
                "the album artist setting in {} is {value}, which this version cannot use; set it with `rustunes config album-artist shared` or `rustunes config album-artist tags`",
                file.display()
            )
        })
    }

    /// The text placed between artists; `file` names the settings file in
    /// an error.
    fn separator(&self, file: &Path) -> Result<String> {
        let problem = match &self.artist_separator {
            None => return Ok(artists::DEFAULT_SEPARATOR.to_owned()),
            Some(Value::String(text)) => match artists::separator_problem(text) {
                None => return Ok(text.clone()),
                Some(problem) => problem,
            },
            Some(_) => "the separator is not text",
        };
        anyhow::bail!(
            "the artist separator in {} cannot be used: {problem}; set another with `rustunes config artist-separator TEXT`, such as the default with `rustunes config artist-separator \"{}\"`",
            file.display(),
            artists::DEFAULT_SEPARATOR
        )
    }

    /// How artists are sent, with each absent setting at its default.
    fn artists(&self, file: &Path) -> Result<artists::Settings> {
        Ok(artists::Settings {
            album_artist: self.album_artist(file)?,
            separator: self.separator(file)?,
        })
    }
}

/// One hand-set entry: an ID (a string or a number) or `none`; `None` when
/// this version cannot use it.
fn parse_override(value: &Value) -> Option<Override> {
    match value {
        Value::String(word) if word == "none" => Some(Override::None),
        Value::String(_) | Value::Number(_) => {
            serde_json::from_value(value.clone()).ok().map(Override::Id)
        }
        _ => None,
    }
}

/// The store country lookups use until one is set.
pub(crate) const DEFAULT_COUNTRY: &str = "us";

/// What linking album artists to Apple Music needs, when it is on.
pub(crate) struct ArtistLinkSettings {
    pub(crate) country: String,
    pub(crate) overrides: Vec<(String, Override)>,
}

/// The settings file.
pub(super) fn path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(path);
        ensure!(path.is_absolute(), "XDG_CONFIG_HOME must be absolute");
        return Ok(path.join("rustunes/config.json"));
    }
    let home = PathBuf::from(std::env::var_os("HOME").context("set HOME or XDG_CONFIG_HOME")?);
    ensure!(home.is_absolute(), "HOME must be absolute");
    Ok(home.join(".config/rustunes/config.json"))
}

/// The configured library directory, if set.
pub(super) fn optional_library() -> Result<Option<PathBuf>> {
    let file = path()?;
    read(&file)?.library(&file)
}

/// Whether new FLACs are sent as ALAC, from the settings file: off unless
/// `config convert-flac on` turned it on.
pub(super) fn convert_flac() -> Result<bool> {
    let file = path()?;
    read(&file)?.convert_flac(&file)
}

/// The artist-link settings, or `None` while `link-artists` is off (no
/// network access, nothing sent). Every part is checked, so a setting this
/// version cannot use fails the command before it starts.
pub(super) fn artist_links() -> Result<Option<ArtistLinkSettings>> {
    let file = path()?;
    let settings = read(&file)?;
    if !settings.link_artists(&file)? {
        return Ok(None);
    }
    Ok(Some(ArtistLinkSettings {
        country: settings.store_country(&file)?,
        overrides: settings.overrides(&file)?,
    }))
}

/// The settings in `path`, as written: an artist setting is checked where
/// it is used.
fn read(path: &Path) -> Result<Settings> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("reading the settings in {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// How artists are sent to the phone, from the settings file.
pub(super) fn artists() -> Result<artists::Settings> {
    let file = path()?;
    read(&file)?.artists(&file)
}

/// Replace the settings file whole: a reader sees the old file or the new.
fn write(path: &Path, settings: &Settings) -> Result<()> {
    let directory = path.parent().context("settings file has no directory")?;
    fs::create_dir_all(directory).with_context(|| format!("creating {}", directory.display()))?;
    let temporary = path.with_extension("json.new");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .open(&temporary)?;
    file.write_all(&serde_json::to_vec_pretty(settings)?)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    fs::File::open(directory)?.sync_all()?;
    Ok(())
}

/// The library directory `sync` mirrors. Without one, the error names the
/// command that sets it.
pub(super) fn library() -> Result<PathBuf> {
    optional_library()?.context(
        "no library directory is set; set the directory `rustunes sync` mirrors with:\n  rustunes config library DIR\nor send tracks from any directory or file with `rustunes push PATH`",
    )
}

/// What a `config` command did: under `--message-format json` the `config`
/// record (the settings file, the command's `fields` and whether it
/// changed); otherwise what `print` writes.
fn report(
    file: &Path,
    fields: &[(&str, Value)],
    changed: bool,
    print: impl FnOnce(),
) -> Result<()> {
    if super::machine::enabled() {
        let mut record = Map::new();
        record.insert("file".to_owned(), serde_json::json!(file));
        for (key, value) in fields {
            record.insert((*key).to_owned(), value.clone());
        }
        record.insert("changed".to_owned(), Value::Bool(changed));
        return super::machine::report("config", &record);
    }
    print();
    Ok(())
}

/// An on/off setting as the `config` commands print it.
fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// `config library [DIR]`: set the library directory, or print it.
pub(super) fn set_library(directory: Option<&Path>) -> Result<()> {
    let file = path()?;
    let mut settings = read(&file)?;
    let Some(directory) = directory else {
        let current = settings.library(&file)?;
        return report(
            &file,
            &[("library", serde_json::json!(&current))],
            false,
            || match &current {
                Some(library) => println!("{}", library.display()),
                None => eprintln!(
                    "No library directory is set; set one with `rustunes config library DIR`."
                ),
            },
        );
    };
    let library =
        fs::canonicalize(directory).with_context(|| format!("opening {}", directory.display()))?;
    ensure!(
        library.is_dir(),
        "{} is not a directory; `push` sends a single file",
        library.display()
    );
    let library_str = library
        .to_str()
        .context("the library directory's path is not UTF-8")?;
    settings.library = Some(Value::String(library_str.to_owned()));
    write(&file, &settings)?;
    report(
        &file,
        &[("library", serde_json::json!(&library))],
        true,
        || {
            println!("Library directory: {}", library.display());
            println!("`rustunes sync` now mirrors it to the phone.");
        },
    )
}

/// `config convert-flac [on|off]`: turn sending new FLACs as ALAC on or off,
/// or print the setting. Setting it works whatever the file held before.
pub(super) fn set_convert_flac(on: Option<bool>) -> Result<()> {
    let file = path()?;
    let mut settings = read(&file)?;
    let Some(on) = on else {
        let current = settings.convert_flac(&file)?;
        return report(
            &file,
            &[("convert_flac", Value::Bool(current))],
            false,
            || {
                println!("{}", on_off(current));
            },
        );
    };
    let before = settings.convert_flac(&file).ok();
    settings.convert_flac = Some(Value::Bool(on));
    write(&file, &settings)?;
    let changed = before != Some(on);
    report(&file, &[("convert_flac", Value::Bool(on))], changed, || {
        println!(
            "Convert FLAC: {}. {}",
            on_off(on),
            if on {
                "`rustunes sync` and `rustunes push` send new FLAC songs as ALAC, converted with FFmpeg."
            } else {
                "`rustunes sync` and `rustunes push` send FLAC songs as they are."
            }
        );
        if changed {
            println!("Songs already on the phone stay as they are.");
        }
    })
}

/// What turning on `link-artists` does, as the question before it says it.
const LINK_ARTISTS_WARNING: &str = "Linking artists to Apple Music:
- When you sync, push or plan, rustunes looks your album artists up on Apple Music. It sends Apple the album artist names and song titles it searches for.
- `rustunes sync` and `rustunes push` write the Apple Music artist ID they find into your .m4a song files. This changes the files themselves (the sound stays the same). Back up your library folder before you turn this on.
- The phone then shows each linked artist's own picture.";

/// The yes or no to turning on `link-artists`: `yes` answers it, otherwise
/// it is asked on the terminal, or with a `confirm` record for programs.
fn confirm_link_artists(yes: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    let question = "Turn on artist linking?";
    if super::machine::enabled() {
        return super::machine::confirm(
            "link_artists",
            format!("{LINK_ARTISTS_WARNING}\n{question}"),
            serde_json::json!({"writes_files": true, "sends_to_apple": true}),
        );
    }
    eprintln!("{LINK_ARTISTS_WARNING}");
    ensure!(
        std::io::stdin().is_terminal(),
        "turning on artist linking needs a yes: run the command in a terminal, or add --yes"
    );
    eprint!("{question} [y/N] ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// `config link-artists [on|off]`: turn linking album artists to Apple Music
/// on or off, or print the setting. Turning it on asks first, since it
/// writes into the user's song files.
pub(super) fn set_link_artists(on: Option<bool>, yes: bool) -> Result<()> {
    let file = path()?;
    let mut settings = read(&file)?;
    let Some(on) = on else {
        let current = settings.link_artists(&file)?;
        return report(
            &file,
            &[("link_artists", Value::Bool(current))],
            false,
            || {
                println!("{}", on_off(current));
            },
        );
    };
    let before = settings.link_artists(&file).ok();
    let changed = before != Some(on);
    if on && changed && !confirm_link_artists(yes)? {
        if super::machine::enabled() {
            super::machine::outcome("declined");
        }
        let current = match before {
            Some(current) => Value::Bool(current),
            None => Value::String("unusable".into()),
        };
        return report(&file, &[("link_artists", current)], false, || {
            if before.is_some() {
                println!("Artist linking stays off.");
            } else {
                println!(
                    "Artist linking was not changed; its current value in {} cannot be used. Set it with `rustunes config link-artists on` or `rustunes config link-artists off`.",
                    file.display()
                );
            }
        });
    }
    settings.link_artists = Some(Value::Bool(on));
    write(&file, &settings)?;
    report(&file, &[("link_artists", Value::Bool(on))], changed, || {
        if on {
            println!(
                "Link artists: on. `rustunes sync`, `push` and `plan` look album artists up on Apple Music; `sync` and `push` send the IDs with new .m4a songs and write them into the .m4a files."
            );
            if changed {
                println!(
                    "The phone keeps an ID only for an artist new to it: for an artist already on the phone, remove their songs and sync them again."
                );
            }
        } else {
            println!("Link artists: off. rustunes no longer looks artists up or sends their IDs.");
            if changed {
                println!(
                    "IDs already sent stay on the phone, and IDs written into your files stay in them."
                );
            }
        }
    })
}

/// `config store-country [CC]`: the Apple Music store the lookups search, or
/// print it.
pub(super) fn set_store_country(country: Option<&str>) -> Result<()> {
    let file = path()?;
    let mut settings = read(&file)?;
    let Some(country) = country else {
        let current = settings.store_country(&file)?;
        return report(
            &file,
            &[("store_country", Value::String(current.clone()))],
            false,
            || println!("{current}"),
        );
    };
    let country = artist_links::country(country)?;
    let before = settings.store_country(&file).ok();
    settings.store_country = Some(Value::String(country.clone()));
    write(&file, &settings)?;
    let changed = before.as_deref() != Some(country.as_str());
    report(
        &file,
        &[("store_country", Value::String(country.clone()))],
        changed,
        || println!("Apple Music store country: {country}."),
    )
}

/// One album artist's hand-set link as `config artist-link` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ArtistLinkState {
    Auto,
    Id(AppleMusicArtistId),
    Never,
    Unusable,
}

impl ArtistLinkState {
    fn from_written(value: &Value) -> Self {
        match parse_override(value) {
            Some(Override::Id(id)) => Self::Id(id),
            Some(Override::None) => Self::Never,
            None => Self::Unusable,
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Auto => Value::String("auto".into()),
            Self::Id(id) => Value::String(id.to_string()),
            Self::Never => Value::String("none".into()),
            Self::Unusable => Value::String("unusable".into()),
        }
    }
}

enum StoredLinks {
    Entries(Vec<(String, ArtistLinkState)>),
    Unusable,
}

impl StoredLinks {
    fn from_settings(settings: &Settings) -> Self {
        match &settings.artist_links {
            None => Self::Entries(Vec::new()),
            Some(Value::Object(entries)) => Self::Entries(
                entries
                    .iter()
                    .map(|(name, value)| (name.clone(), ArtistLinkState::from_written(value)))
                    .collect(),
            ),
            Some(_) => Self::Unusable,
        }
    }

    fn find(&self, folded: &str) -> ArtistLinkState {
        match self {
            Self::Unusable => ArtistLinkState::Unusable,
            Self::Entries(entries) => entries
                .iter()
                .find(|(key, _)| artist_links::fold(key) == folded)
                .map_or(ArtistLinkState::Auto, |(_, state)| state.clone()),
        }
    }
}

fn unusable_artist_link_hint(name: &str) -> String {
    format!("cannot be used; set it again with `rustunes config artist-link {name:?} ID|none|auto`")
}

/// `config artist-link [NAME [ID|none|auto]]`: set one album artist's Apple
/// Music artist ID by hand, never link it (`none`), or go back to the lookup
/// (`auto`). With a name only, print that artist's setting; with nothing,
/// every artist set by hand. Only the named artist's entry is read, so one
/// this version cannot use is shown as such and replaced, never refused.
pub(super) fn set_artist_link(name: Option<&str>, value: Option<&str>) -> Result<()> {
    let file = path()?;
    let mut settings = read(&file)?;
    let stored = StoredLinks::from_settings(&settings);
    let Some(name) = name else {
        return list_artist_links(&file, &stored);
    };
    ensure!(
        !artist_links::fold(name).is_empty(),
        "an album artist name needs a letter or digit"
    );
    let Some(value) = value else {
        return show_artist_link(&file, &stored, name);
    };
    update_artist_link(&file, &mut settings, &stored, name, value)
}

fn list_artist_links(file: &Path, stored: &StoredLinks) -> Result<()> {
    let artist_links = match stored {
        StoredLinks::Unusable => Value::String("unusable".into()),
        StoredLinks::Entries(entries) => {
            let links: Map<String, Value> = entries
                .iter()
                .map(|(name, state)| (name.clone(), state.to_json()))
                .collect();
            Value::Object(links)
        }
    };
    report(
        file,
        &[("artist_links", artist_links)],
        false,
        || match stored {
            StoredLinks::Unusable => eprintln!(
                "The album artists set by hand in {} cannot be used; set each one again with `rustunes config artist-link \"NAME\" ID|none|auto`.",
                file.display()
            ),
            StoredLinks::Entries(entries) if entries.is_empty() => eprintln!(
                "No album artist is set by hand; set one with `rustunes config artist-link \"NAME\" ID|none|auto`."
            ),
            StoredLinks::Entries(entries) => {
                for (name, state) in entries {
                    match state {
                        ArtistLinkState::Id(id) => println!("{name}: {id}"),
                        ArtistLinkState::Never => println!("{name}: none"),
                        ArtistLinkState::Unusable => {
                            println!("{name}: {}", unusable_artist_link_hint(name));
                        }
                        ArtistLinkState::Auto => println!("{name}: auto"),
                    }
                }
            }
        },
    )
}

fn show_artist_link(file: &Path, stored: &StoredLinks, name: &str) -> Result<()> {
    let folded = artist_links::fold(name);
    let current = stored.find(&folded);
    report(
        file,
        &[
            ("album_artist", Value::String(name.to_owned())),
            ("artist_link", current.to_json()),
        ],
        false,
        || {
            if matches!(stored, StoredLinks::Unusable) {
                eprintln!(
                    "The album artists set by hand in {} cannot be used; set this artist with `rustunes config artist-link {name:?} ID|none|auto`.",
                    file.display()
                );
            } else {
                match &current {
                    ArtistLinkState::Id(id) => println!("{id}"),
                    ArtistLinkState::Never => println!("none"),
                    ArtistLinkState::Unusable => println!("{}", unusable_artist_link_hint(name)),
                    ArtistLinkState::Auto => println!("auto"),
                }
            }
        },
    )
}

fn update_artist_link(
    file: &Path,
    settings: &mut Settings,
    stored: &StoredLinks,
    name: &str,
    value: &str,
) -> Result<()> {
    let folded = artist_links::fold(name);
    let current = stored.find(&folded);
    let target = match value.trim().to_ascii_lowercase().as_str() {
        "auto" => ArtistLinkState::Auto,
        "none" => ArtistLinkState::Never,
        id => ArtistLinkState::Id(id.parse().with_context(|| {
            format!("{value:?} is not an Apple Music artist ID (a number), none or auto")
        })?),
    };
    // `auto` looks the artist up again: what earlier lookups found goes
    // first, in every store country, so nothing changes when it cannot.
    let forgot = target == ArtistLinkState::Auto && super::artist_lookup::forget_lookup(name)?;
    // One entry per artist, matched as the lookups match names; the others
    // stay exactly as written. A setting that is no list of artists is
    // replaced.
    let mut written: Map<String, Value> = match settings.artist_links.take() {
        Some(Value::Object(entries)) => entries,
        _ => Map::new(),
    };
    written.retain(|key, _| artist_links::fold(key) != folded);
    match &target {
        ArtistLinkState::Id(id) => {
            written.insert(name.to_owned(), Value::String(id.to_string()));
        }
        ArtistLinkState::Never => {
            written.insert(name.to_owned(), Value::String("none".into()));
        }
        ArtistLinkState::Auto | ArtistLinkState::Unusable => {}
    }
    settings.artist_links = (!written.is_empty()).then_some(Value::Object(written));
    write(file, settings)?;
    let changed = current != target || forgot;
    report(
        file,
        &[
            ("album_artist", Value::String(name.to_owned())),
            ("artist_link", target.to_json()),
        ],
        changed,
        || match target {
            ArtistLinkState::Id(id) => println!(
                "{name}: Apple Music artist {id}. Their songs carry this ID from the next sync."
            ),
            ArtistLinkState::Never => println!(
                "{name}: never linked. rustunes sends no artist ID for them (one already on the phone stays)."
            ),
            ArtistLinkState::Auto | ArtistLinkState::Unusable => {
                println!("{name}: looked up on Apple Music again by the next sync, push or plan.");
                println!(
                    "If their .m4a songs carry an Apple Music artist ID, that one is used; to use another, run `rustunes config artist-link {name:?} ID` (or `none`)."
                );
            }
        },
    )
}

/// The line telling that tracks already on the phone follow a change.
const FOLLOWS: &str = "Songs already on the phone change at the next sync.";

/// `config album-artist [shared|tags]`: set where album artists come from,
/// or print it. Setting it works whatever the file held before.
pub(super) fn set_album_artist(mode: Option<AlbumArtistMode>) -> Result<()> {
    let file = path()?;
    let mut settings = read(&file)?;
    let Some(mode) = mode else {
        let current = settings.album_artist(&file)?;
        return report(
            &file,
            &[("album_artist", serde_json::to_value(current)?)],
            false,
            || println!("{}", current.as_str()),
        );
    };
    let before = settings.album_artist(&file).ok();
    settings.album_artist = Some(serde_json::to_value(mode)?);
    write(&file, &settings)?;
    let changed = before != Some(mode);
    report(
        &file,
        &[("album_artist", serde_json::to_value(mode)?)],
        changed,
        || {
            println!(
                "Album artist: {}. {}",
                mode.as_str(),
                match mode {
                    AlbumArtistMode::Shared =>
                        "The songs of an album are listed under the one artist they all share.",
                    AlbumArtistMode::Tags =>
                        "Each song is listed under its file's album artist, or under all its artists without one.",
                }
            );
            if changed {
                println!("{FOLLOWS}");
            }
        },
    )
}

/// `config artist-separator [TEXT]`: set the text placed between artists,
/// or print it. Setting it works whatever the file held before.
pub(super) fn set_artist_separator(separator: Option<&str>) -> Result<()> {
    let file = path()?;
    let mut settings = read(&file)?;
    let Some(separator) = separator else {
        let current = settings.separator(&file)?;
        return report(
            &file,
            &[("artist_separator", Value::String(current.clone()))],
            false,
            || println!("{current:?}"),
        );
    };
    if let Some(problem) = artists::separator_problem(separator) {
        anyhow::bail!(
            "{problem}; choose a text with a space and no letters or digits, such as \"; \" or \" & \""
        );
    }
    let before = settings.separator(&file).ok();
    settings.artist_separator = Some(Value::String(separator.to_owned()));
    write(&file, &settings)?;
    let changed = before.as_deref() != Some(separator);
    report(
        &file,
        &[("artist_separator", Value::String(separator.to_owned()))],
        changed,
        || {
            println!(
                "Artist separator: {separator:?}. A song by two artists reads {:?}.",
                artists::join(&["Artist A", "Artist B"], separator)
            );
            if changed {
                println!("{FOLLOWS}");
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_tolerate_other_versions_keys() {
        let directory =
            std::env::temp_dir().join(format!("rustunes-config-{}", std::process::id()));
        let file = directory.join("rustunes/config.json");
        assert!(read(&file).unwrap().library(&file).unwrap().is_none());
        write(
            &file,
            &Settings {
                library: Some(Value::String("/music".into())),
                ..Settings::default()
            },
        )
        .unwrap();
        assert_eq!(
            read(&file).unwrap().library(&file).unwrap().as_deref(),
            Some(Path::new("/music"))
        );
        fs::write(&file, br#"{"library":"/other","added_later":{"x":1}}"#).unwrap();
        assert_eq!(
            read(&file).unwrap().library(&file).unwrap().as_deref(),
            Some(Path::new("/other"))
        );
        // A non-string library value still parses the file so unrelated
        // settings and `config library DIR` keep working.
        fs::write(&file, br#"{"library":123,"convert_flac":true}"#).unwrap();
        let settings = read(&file).unwrap();
        assert!(settings.convert_flac(&file).unwrap());
        let error = settings.library(&file).unwrap_err().to_string();
        assert!(error.contains("rustunes config library DIR"), "{error}");
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn convert_flac_is_off_unless_set_and_keeps_other_keys() {
        let directory =
            std::env::temp_dir().join(format!("rustunes-config-flac-{}", std::process::id()));
        let file = directory.join("rustunes/config.json");
        assert!(!read(&file).unwrap().convert_flac(&file).unwrap());
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, br#"{"library":"/music","added_later":{"x":1}}"#).unwrap();
        let mut settings = read(&file).unwrap();
        assert!(!settings.convert_flac(&file).unwrap());
        settings.convert_flac = Some(Value::Bool(true));
        write(&file, &settings).unwrap();
        let written: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            written,
            serde_json::json!({"library": "/music", "convert_flac": true, "added_later": {"x": 1}})
        );
        assert!(read(&file).unwrap().convert_flac(&file).unwrap());
        fs::write(&file, br#"{"library":"/music","convert_flac":false}"#).unwrap();
        assert!(!read(&file).unwrap().convert_flac(&file).unwrap());
        // A value this version cannot use is refused where it is used; the
        // file still reads, so `config convert-flac on` can replace it.
        fs::write(&file, br#"{"library":"/music","convert_flac":"yes"}"#).unwrap();
        let settings = read(&file).unwrap();
        assert_eq!(
            settings.library(&file).unwrap().as_deref(),
            Some(Path::new("/music"))
        );
        let error = settings.convert_flac(&file).unwrap_err().to_string();
        assert!(error.contains("rustunes config convert-flac on"), "{error}");
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn artist_settings_default_when_absent_and_keep_other_keys() {
        let directory =
            std::env::temp_dir().join(format!("rustunes-config-artists-{}", std::process::id()));
        let file = directory.join("rustunes/config.json");
        assert_eq!(
            read(&file).unwrap().artists(&file).unwrap(),
            artists::Settings::default()
        );
        assert_eq!(artists::Settings::default().separator, "; ");
        assert_eq!(
            artists::Settings::default().album_artist,
            AlbumArtistMode::Shared
        );
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            &file,
            br#"{"library":"/music","phones":{"x":{"library":"/y"}},"added_later":1}"#,
        )
        .unwrap();
        let mut settings = read(&file).unwrap();
        settings.album_artist = Some(serde_json::json!("tags"));
        settings.artist_separator = Some(serde_json::json!(" & "));
        write(&file, &settings).unwrap();
        let written: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            written,
            serde_json::json!({"library": "/music", "phones": {"x": {"library": "/y"}},
                "added_later": 1, "album_artist": "tags", "artist_separator": " & "})
        );
        assert_eq!(
            read(&file).unwrap().artists(&file).unwrap(),
            artists::Settings {
                album_artist: AlbumArtistMode::Tags,
                separator: " & ".into()
            }
        );
        // Back to the defaults: the keys go.
        let mut settings = read(&file).unwrap();
        settings.album_artist = None;
        settings.artist_separator = None;
        write(&file, &settings).unwrap();
        let written: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            written,
            serde_json::json!({"library": "/music", "phones": {"x": {"library": "/y"}},
                "added_later": 1})
        );
        // A value this version cannot use is refused where it is used, with
        // what to do; the file still reads, so the other settings work and
        // the command that names the fix can replace the value.
        for (bad, fix) in [
            (
                &br#"{"library":"/music","artist_separator":""}"#[..],
                "config artist-separator",
            ),
            (
                br#"{"library":"/music","artist_separator":"   "}"#,
                "config artist-separator",
            ),
            (
                br#"{"library":"/music","artist_separator":";\n"}"#,
                "config artist-separator",
            ),
            (
                br#"{"library":"/music","artist_separator":"0123456789"}"#,
                "config artist-separator",
            ),
            (
                br#"{"library":"/music","artist_separator":"and"}"#,
                "config artist-separator \"; \"",
            ),
            (
                br#"{"library":"/music","artist_separator":"/"}"#,
                "config artist-separator \"; \"",
            ),
            (
                br#"{"library":"/music","artist_separator":7}"#,
                "config artist-separator",
            ),
            (
                br#"{"library":"/music","album_artist":"everyone"}"#,
                "config album-artist",
            ),
        ] {
            fs::write(&file, bad).unwrap();
            let mut settings = read(&file).unwrap();
            assert_eq!(
                settings.library(&file).unwrap().as_deref(),
                Some(Path::new("/music"))
            );
            let error = format!("{:#}", settings.artists(&file).err().unwrap());
            assert!(error.contains(fix), "{error}");
            settings.album_artist = None;
            settings.artist_separator = None;
            write(&file, &settings).unwrap();
            assert_eq!(
                read(&file).unwrap().artists(&file).unwrap(),
                artists::Settings::default()
            );
        }
        fs::remove_dir_all(&directory).unwrap();
    }
}
