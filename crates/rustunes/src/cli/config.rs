//! This host's settings: the library directory `sync` mirrors and `push` and
//! `pull` default to, and whether new FLACs are sent as ALAC. They live in
//! `XDG_CONFIG_HOME/rustunes/config.json` (`~/.config/rustunes/config.json`):
//!
//! ```json
//! {"library": "/music", "convert_flac": true}
//! ```
//!
//! A setting that is absent has its default. Keys this version does not know
//! are kept when it rewrites the file, and ignored otherwise, so a file
//! written by another version still reads. A convert-flac setting this
//! version cannot use is refused where it is used, never when the file is
//! read, so the command that replaces it still runs.
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Settings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) library: Option<PathBuf>,
    /// `true` or `false`, as written; absent means `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    convert_flac: Option<Value>,
    #[serde(flatten)]
    other: Map<String, Value>,
}

impl Settings {
    /// Whether `sync`, `push` and `plan` send each new FLAC as an ALAC
    /// converted from it; `file` names the settings file in an error.
    fn convert_flac(&self, file: &Path) -> Result<bool> {
        match &self.convert_flac {
            None => Ok(false),
            Some(Value::Bool(on)) => Ok(*on),
            Some(value) => bail!(
                "the convert-flac setting in {} is {value}, which this version cannot use; set it with `rustunes config convert-flac on` or `rustunes config convert-flac off`",
                file.display()
            ),
        }
    }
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

pub(super) fn load() -> Result<Settings> {
    read(&path()?)
}

/// Whether new FLACs are sent as ALAC, from the settings file: off unless
/// `config convert-flac on` turned it on.
pub(super) fn convert_flac() -> Result<bool> {
    let file = path()?;
    read(&file)?.convert_flac(&file)
}

fn read(path: &Path) -> Result<Settings> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("reading the settings in {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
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
    load()?.library.context(
        "no library directory is set; set the directory `rustunes sync` mirrors with:\n  rustunes config library DIR\nor send tracks from any directory or file with `rustunes push PATH`",
    )
}

/// What a `config` command did to one setting: under `--message-format json`
/// the `config` record (the settings file, the setting's value under `key`
/// and whether it changed); otherwise what `print` writes.
fn report(
    file: &Path,
    key: &str,
    value: impl Serialize,
    changed: bool,
    print: impl FnOnce(),
) -> Result<()> {
    if super::machine::enabled() {
        return super::machine::report(
            "config",
            &serde_json::json!({"file": file, key: value, "changed": changed}),
        );
    }
    print();
    Ok(())
}

/// `config library [DIR]`: set the library directory, or print it.
pub(super) fn set_library(directory: Option<&Path>) -> Result<()> {
    let file = path()?;
    let mut settings = read(&file)?;
    let Some(directory) = directory else {
        return report(
            &file,
            "library",
            &settings.library,
            false,
            || match &settings.library {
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
    library
        .to_str()
        .context("the library directory's path is not UTF-8")?;
    settings.library = Some(library.clone());
    write(&file, &settings)?;
    report(&file, "library", &library, true, || {
        println!("Library directory: {}", library.display());
        println!("`rustunes sync` now mirrors it to the phone.");
    })
}

/// `config convert-flac [on|off]`: turn sending new FLACs as ALAC on or off,
/// or print the setting. Setting it works whatever the file held before.
pub(super) fn set_convert_flac(on: Option<bool>) -> Result<()> {
    let file = path()?;
    let mut settings = read(&file)?;
    let on_off = |on| if on { "on" } else { "off" };
    let Some(on) = on else {
        let current = settings.convert_flac(&file)?;
        return report(&file, "convert_flac", current, false, || {
            println!("{}", on_off(current));
        });
    };
    let before = settings.convert_flac(&file).ok();
    settings.convert_flac = Some(Value::Bool(on));
    write(&file, &settings)?;
    let changed = before != Some(on);
    report(&file, "convert_flac", on, changed, || {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_tolerate_other_versions_keys() {
        let directory =
            std::env::temp_dir().join(format!("rustunes-config-{}", std::process::id()));
        let file = directory.join("rustunes/config.json");
        assert!(read(&file).unwrap().library.is_none());
        write(
            &file,
            &Settings {
                library: Some("/music".into()),
                ..Settings::default()
            },
        )
        .unwrap();
        assert_eq!(
            read(&file).unwrap().library.as_deref(),
            Some(Path::new("/music"))
        );
        fs::write(&file, br#"{"library":"/other","added_later":{"x":1}}"#).unwrap();
        assert_eq!(
            read(&file).unwrap().library.as_deref(),
            Some(Path::new("/other"))
        );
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
        assert_eq!(settings.library.as_deref(), Some(Path::new("/music")));
        let error = settings.convert_flac(&file).unwrap_err().to_string();
        assert!(error.contains("rustunes config convert-flac on"), "{error}");
        fs::remove_dir_all(&directory).unwrap();
    }
}
