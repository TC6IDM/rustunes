//! What earlier lookups found, so each album artist is looked up once: a
//! found ID is kept until `config artist-link NAME auto` drops it, and "not
//! found" or "unclear" is tried again after [`RETRY_AFTER`]. One private JSON
//! file in the state directory, per store country, keyed by the folded name.
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions, TryLockError},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::{AppleMusicArtistId, matching::fold};

/// How long "not found" and "unclear" stand before the next lookup.
pub(crate) const RETRY_AFTER: u64 = 30 * 24 * 60 * 60;
const SCHEMA: &str = "rustunes.artist-links";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub(crate) enum Entry {
    Found {
        name: String,
        apple_music_artist_id: AppleMusicArtistId,
        /// When it was found, in seconds since 1970.
        checked: u64,
    },
    NotFound {
        name: String,
        checked: u64,
    },
    Unclear {
        name: String,
        apple_music_artist_ids: Vec<AppleMusicArtistId>,
        checked: u64,
    },
}

impl Entry {
    fn checked(&self) -> u64 {
        match self {
            Self::Found { checked, .. }
            | Self::NotFound { checked, .. }
            | Self::Unclear { checked, .. } => *checked,
        }
    }

    /// Whether this answer still stands at `now`.
    pub(crate) fn current(&self, now: u64) -> bool {
        matches!(self, Self::Found { .. }) || now.saturating_sub(self.checked()) < RETRY_AFTER
    }
}

#[derive(Default, Serialize, Deserialize)]
struct CacheFile {
    schema: String,
    countries: BTreeMap<String, BTreeMap<String, Entry>>,
}

/// The largest cache file read; a larger one is kept aside as damaged.
const MAX_BYTES: u64 = 64 << 20;

/// What opening the cache found wrong with its file, for one notice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Trouble {
    /// The file held no cache this version reads. It was kept as `kept`,
    /// and the cache starts again.
    Damaged { kept: PathBuf },
    /// The file could not be read. It stays as it is, and this run keeps no
    /// answers.
    Unreadable { error: String },
}

#[derive(Default)]
pub(crate) struct Cache {
    path: Option<PathBuf>,
    file: CacheFile,
    changed: bool,
    /// Off when the file could not be read: it is never overwritten then.
    read_only: bool,
    /// True when `open` saw a damaged or foreign-schema file while unlocked,
    /// so the caller knows to take the lookup lock to safely rotate and
    /// report it even when no artist needs a lookup.
    damaged_unlocked: bool,
    /// The lookup lock, once taken: held until the cache is dropped.
    lock: Option<File>,
    /// What opening found wrong with the file, if anything.
    pub(crate) trouble: Option<Trouble>,
}

impl Cache {
    /// The cache at `path`. A missing file is an empty cache. A file this
    /// version cannot read is kept aside and the cache starts again; one
    /// that cannot be read at all is left alone, and nothing is saved over
    /// it ([`Cache::trouble`] says which). A link, or a file others can
    /// read, is refused, as every private state file is.
    pub(crate) fn open(path: PathBuf) -> Result<Self> {
        let mut cache = Self {
            path: Some(path),
            ..Self::default()
        };
        cache.read()?;
        Ok(cache)
    }

    /// Read the file again, for [`Cache::open`] and once the lock is held.
    /// Damaged or foreign-schema files are only moved aside once the lookup
    /// lock is held, so concurrent runs never race to rename the same file.
    fn read(&mut self) -> Result<()> {
        let path = self.path.clone().context("the cache has no file")?;
        let locked = self.lock.is_some();
        self.read_only = false;
        self.damaged_unlocked = false;
        self.trouble = None;
        self.file = match read_private(&path) {
            Ok(None) => CacheFile::default(),
            Ok(Some(bytes)) => match serde_json::from_slice::<CacheFile>(&bytes) {
                Ok(file) if file.schema == SCHEMA => file,
                Ok(_) | Err(_) => {
                    if locked {
                        let kept = path.with_extension("json.damaged");
                        match fs::rename(&path, &kept) {
                            Ok(()) => {
                                tracing::warn!(path = %path.display(), kept = %kept.display(), "artist lookup cache unreadable; kept aside and started again");
                                self.trouble = Some(Trouble::Damaged { kept });
                            }
                            Err(error) => self.unreadable(&path, &error.into()),
                        }
                    } else {
                        // Do not overwrite an unmoved damaged file while unlocked.
                        self.read_only = true;
                        self.damaged_unlocked = true;
                    }
                    CacheFile::default()
                }
            },
            Err(Refused(error)) => return Err(error),
            Err(Failed(error)) => {
                self.unreadable(&path, &error);
                CacheFile::default()
            }
        };
        Ok(())
    }

    fn unreadable(&mut self, path: &Path, error: &anyhow::Error) {
        tracing::warn!(path = %path.display(), error = %format!("{error:#}"), "artist lookup cache unreadable; this run keeps no answers");
        self.read_only = true;
        self.trouble = Some(Trouble::Unreadable {
            error: format!("{error:#}"),
        });
    }

    /// A cache kept only in memory, for tests.
    #[cfg(test)]
    pub(crate) fn in_memory() -> Self {
        Self::default()
    }

    /// Take the lookup lock, which one run at a time holds while it sends
    /// requests to Apple and saves their answers, so two runs never exceed
    /// Apple's pace together or save over each other. When another run holds
    /// it, `waiting` is told once and this one waits. With the lock held,
    /// the file is read again, so what that run found is used. Whether it
    /// had to wait. Taken before anything changes; a cache in memory has
    /// none to take.
    pub(crate) fn lock(&mut self, waiting: &mut dyn FnMut() -> Result<()>) -> Result<bool> {
        let Some(path) = &self.path else {
            return Ok(false);
        };
        if self.lock.is_some() {
            return Ok(false);
        }
        ensure!(!self.changed, "the lookup lock is taken before any change");
        let directory = path.parent().context("cache file has no directory")?;
        crate::engine::state::layout::private_directory(directory)?;
        let lock = path.with_extension("lock");
        match fs::symlink_metadata(&lock) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                anyhow::bail!(
                    "{} must be a regular file, not a link; remove it and run the command again",
                    lock.display()
                );
            }
            Ok(metadata) if !metadata.is_file() => {
                anyhow::bail!(
                    "{} must be a regular file; remove it and run the command again",
                    lock.display()
                );
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("checking the artist lookup lock {}", lock.display())
                });
            }
        }
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&lock)
        {
            Ok(file) => file,
            Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                anyhow::bail!(
                    "{} must be a regular file, not a link; remove it and run the command again",
                    lock.display()
                );
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("opening the artist lookup lock {}", lock.display()));
            }
        };
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file(),
            "{} must be a regular file; remove it and run the command again",
            lock.display()
        );
        ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "{} must be readable only by you; make it private with `chmod 600 {}`",
            lock.display(),
            lock.display()
        );
        let waited = match file.try_lock() {
            Ok(()) => false,
            Err(TryLockError::WouldBlock) => {
                waiting()?;
                file.lock()
                    .with_context(|| format!("locking {}", lock.display()))?;
                true
            }
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("locking {}", lock.display()));
            }
        };
        self.lock = Some(file);
        self.read()?;
        Ok(waited)
    }

    pub(crate) fn get(&self, country: &str, name: &str) -> Option<&Entry> {
        self.file.countries.get(country)?.get(&fold(name))
    }

    pub(crate) fn put(&mut self, country: &str, entry: Entry) {
        let name = match &entry {
            Entry::Found { name, .. }
            | Entry::NotFound { name, .. }
            | Entry::Unclear { name, .. } => fold(name),
        };
        self.file
            .countries
            .entry(country.to_owned())
            .or_default()
            .insert(name, entry);
        self.changed = true;
    }

    /// Drop every country's answer for `name`, so the next run looks it up
    /// again. Whether there was one.
    pub(crate) fn forget(&mut self, name: &str) -> bool {
        let name = fold(name);
        let mut forgot = false;
        for entries in self.file.countries.values_mut() {
            forgot |= entries.remove(&name).is_some();
        }
        self.file.countries.retain(|_, entries| !entries.is_empty());
        self.changed |= forgot;
        forgot
    }

    /// Whether changes reach the file: not when it could not be read.
    pub(crate) fn saves(&self) -> bool {
        self.path.is_some() && !self.read_only
    }

    /// Whether opening saw a damaged or foreign-schema file while unlocked,
    /// waiting for the lookup lock to safely rotate and report it.
    pub(crate) fn needs_damage_rotation(&self) -> bool {
        self.damaged_unlocked
    }

    /// Write the cache if it changed: a private file, replaced whole, so a
    /// reader sees the old file or the new. The temporary file of a write
    /// that fails is removed.
    pub(crate) fn save(&mut self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if !self.changed || self.read_only {
            return Ok(());
        }
        let directory = path.parent().context("cache file has no directory")?;
        crate::engine::state::layout::private_directory(directory)?;
        self.file.schema = SCHEMA.into();
        let temporary = path.with_extension("json.new");
        let written = (|| -> Result<()> {
            // Unlink any stale temporary file left by a killed run so
            // `create_new` neither wedges nor inherits loose permissions.
            let _ = fs::remove_file(&temporary);
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&temporary)
                .with_context(|| format!("writing {}", temporary.display()))?;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.write_all(&serde_json::to_vec_pretty(&self.file)?)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            fs::rename(&temporary, path)?;
            File::open(directory)?.sync_all()?;
            Ok(())
        })();
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written?;
        self.changed = false;
        Ok(())
    }
}

/// Why the file could not be read: a file that must not be read at all, or
/// one that failed.
enum ReadError {
    Refused(anyhow::Error),
    Failed(anyhow::Error),
}
use ReadError::{Failed, Refused};

/// The private file at `path`, `None` when there is none. A link, or a file
/// the group or others can read, is refused.
fn read_private(path: &Path) -> std::result::Result<Option<Vec<u8>>, ReadError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Failed(error.into())),
    };
    if metadata.file_type().is_symlink() {
        return Err(Refused(anyhow::anyhow!(
            "{} must be a regular file, not a link; remove it, and rustunes looks the artists up again",
            path.display()
        )));
    }
    if !metadata.is_file() {
        return Err(Refused(anyhow::anyhow!(
            "{} must be a regular file; remove it, and rustunes looks the artists up again",
            path.display()
        )));
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(Refused(anyhow::anyhow!(
            "{} must be readable only by you; make it private with `chmod 600 {}`",
            path.display(),
            path.display()
        )));
    }
    // A file larger than a cache grows reads as no cache: kept aside.
    if metadata.len() > MAX_BYTES {
        return Ok(Some(Vec::new()));
    }
    let mut bytes = Vec::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .and_then(|file| file.take(MAX_BYTES).read_to_end(&mut bytes))
        .map_err(|error| Failed(error.into()))?;
    Ok(Some(bytes))
}

/// The cache file in the state directory `state`.
pub(crate) fn path(state: &Path) -> PathBuf {
    state.join("artist-links.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A state directory of this test's own, removed first.
    fn state(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "rustunes-artist-cache-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        directory
    }

    fn found(name: &str, id: u64) -> Entry {
        Entry::Found {
            name: name.into(),
            apple_music_artist_id: AppleMusicArtistId::new(id).unwrap(),
            checked: 1000,
        }
    }

    #[test]
    fn answers_are_kept_per_country_and_retried_after_a_month() {
        let directory = state("kept");
        let file = path(&directory);
        let mut cache = Cache::open(file.clone()).unwrap();
        assert!(cache.get("de", "The Lanterns").is_none());
        cache.put("de", found("The Lanterns", 11));
        cache.put(
            "de",
            Entry::NotFound {
                name: "Glass Kites".into(),
                checked: 1000,
            },
        );
        cache.save().unwrap();
        let cache = Cache::open(file.clone()).unwrap();
        assert_eq!(cache.trouble, None);
        let found = cache.get("de", "the lanterns").unwrap();
        assert!(
            matches!(found, Entry::Found { apple_music_artist_id, .. } if apple_music_artist_id.get() == 11)
        );
        assert!(found.current(u64::MAX));
        let missing = cache.get("de", "Glass Kites").unwrap();
        assert!(missing.current(1000 + RETRY_AFTER - 1));
        assert!(!missing.current(1000 + RETRY_AFTER));
        assert!(cache.get("us", "The Lanterns").is_none());
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_file_this_version_cannot_read_is_kept_aside_and_started_again() {
        let directory = state("damaged");
        let file = path(&directory);
        let kept = directory.join("artist-links.json.damaged");
        for damaged in [&b"{"[..], br#"{"schema":"other","countries":{}}"#] {
            let mut cache = Cache::open(file.clone()).unwrap();
            cache.put("de", found("The Lanterns", 11));
            cache.save().unwrap();
            fs::write(&file, damaged).unwrap();
            let mut cache = Cache::open(file.clone()).unwrap();
            assert!(cache.get("de", "The Lanterns").is_none());
            cache.lock(&mut || Ok(())).unwrap();
            assert_eq!(cache.trouble, Some(Trouble::Damaged { kept: kept.clone() }));
            assert!(cache.get("de", "The Lanterns").is_none());
            assert_eq!(fs::read(&kept).unwrap(), damaged);
            assert!(!file.exists());
            cache.put("de", found("Glass Kites", 7));
            cache.save().unwrap();
            drop(cache);
            assert!(
                Cache::open(file.clone())
                    .unwrap()
                    .get("de", "Glass Kites")
                    .is_some()
            );
        }
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_read_is_never_saved_over() {
        let directory = state("unreadable");
        let file = path(&directory);
        let mut cache = Cache::open(file.clone()).unwrap();
        cache.put("de", found("The Lanterns", 11));
        cache.save().unwrap();
        let before = fs::read(&file).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&file).is_ok() {
            // Run as a user who reads every file: nothing to test.
            fs::remove_dir_all(&directory).unwrap();
            return;
        }
        let mut cache = Cache::open(file.clone()).unwrap();
        assert!(matches!(cache.trouble, Some(Trouble::Unreadable { .. })));
        assert!(!cache.saves());
        cache.put("de", found("Glass Kites", 7));
        cache.save().unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read(&file).unwrap(), before);
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_link_or_a_file_others_can_read_is_refused() {
        let directory = state("private");
        let file = path(&directory);
        let mut cache = Cache::open(file.clone()).unwrap();
        cache.put("de", found("The Lanterns", 11));
        cache.save().unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        let error = Cache::open(file.clone()).err().unwrap().to_string();
        assert!(error.contains("chmod 600"), "{error}");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let elsewhere = directory.join("elsewhere.json");
        fs::rename(&file, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
        let error = Cache::open(file.clone()).err().unwrap().to_string();
        assert!(error.contains("not a link"), "{error}");
        assert!(error.contains("remove it"), "{error}");
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        let error = Cache::open(file).err().unwrap().to_string();
        assert!(error.contains("regular file"), "{error}");
        assert!(error.contains("remove it"), "{error}");
        assert!(!error.contains("not a link"), "{error}");
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_save_that_fails_leaves_no_temporary_file() {
        let directory = state("failed-save");
        let file = path(&directory);
        let mut cache = Cache::open(file.clone()).unwrap();
        cache.put("de", found("The Lanterns", 11));
        // A directory where the file goes: the last step fails.
        fs::create_dir_all(file.join("in-the-way")).unwrap();
        assert!(cache.save().is_err());
        assert!(!directory.join("artist-links.json.new").exists());
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_second_run_waits_for_the_lookup_lock_then_reads_what_the_first_found() {
        let directory = state("lock");
        let file = path(&directory);
        let mut first = Cache::open(file.clone()).unwrap();
        assert!(!first.lock(&mut || panic!("nobody holds it")).unwrap());
        let mut second = Cache::open(file.clone()).unwrap();
        let (told, heard) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let waited = second
                .lock(&mut || {
                    told.send(()).unwrap();
                    Ok(())
                })
                .unwrap();
            (waited, second.get("de", "The Lanterns").cloned())
        });
        heard.recv().unwrap();
        first.put("de", found("The Lanterns", 11));
        first.save().unwrap();
        drop(first);
        let (waited, seen) = waiter.join().unwrap();
        assert!(waited);
        assert_eq!(seen, Some(found("The Lanterns", 11)));
        assert_eq!(
            fs::metadata(directory.join("artist-links.lock"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn damaged_file_is_only_moved_aside_under_the_lock_and_concurrent_runs_coordinate() {
        let directory = state("damaged-lock");
        let file = path(&directory);
        let kept = directory.join("artist-links.json.damaged");
        fs::create_dir_all(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&file, b"{").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();

        // Both runs open while unlocked: neither renames the damaged file.
        let mut first = Cache::open(file.clone()).unwrap();
        let mut second = Cache::open(file.clone()).unwrap();
        assert!(file.exists());
        assert!(!kept.exists());

        // First takes the lock, moves the damaged file aside, and saves clean.
        first.lock(&mut || panic!("nobody holds it")).unwrap();
        assert_eq!(first.trouble, Some(Trouble::Damaged { kept: kept.clone() }));
        assert!(first.saves());
        assert!(kept.exists());
        first.put("de", found("The Lanterns", 11));
        first.save().unwrap();
        drop(first);

        // Second takes the lock, reads the clean file, is writable, and sees
        // no trouble.
        second.lock(&mut || panic!("first dropped it")).unwrap();
        assert_eq!(second.trouble, None);
        assert!(second.saves());
        assert_eq!(
            second.get("de", "The Lanterns"),
            Some(&found("The Lanterns", 11))
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn read_only_clears_when_the_file_becomes_readable_before_locking() {
        let directory = state("recover-read-only");
        let file = path(&directory);
        let mut init = Cache::open(file.clone()).unwrap();
        init.put("de", found("The Lanterns", 11));
        init.save().unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&file).is_ok() {
            fs::remove_dir_all(&directory).unwrap();
            return;
        }
        let mut cache = Cache::open(file.clone()).unwrap();
        assert!(!cache.saves());
        assert!(matches!(cache.trouble, Some(Trouble::Unreadable { .. })));
        // The file becomes readable again before the lock is taken.
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        cache.lock(&mut || Ok(())).unwrap();
        assert!(cache.saves());
        assert_eq!(cache.trouble, None);
        assert_eq!(
            cache.get("de", "The Lanterns"),
            Some(&found("The Lanterns", 11))
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn save_always_produces_0600_even_with_a_stale_loose_temporary_file() {
        let directory = state("stale-temp");
        let file = path(&directory);
        fs::create_dir_all(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let temporary = file.with_extension("json.new");
        fs::write(&temporary, b"stale").unwrap();
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o644)).unwrap();

        let mut cache = Cache::open(file.clone()).unwrap();
        cache.put("de", found("The Lanterns", 11));
        cache.save().unwrap();
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!temporary.exists());
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn lock_refuses_a_symlink_or_non_regular_file_with_its_fix() {
        let directory = state("lock-refusals");
        let file = path(&directory);
        let lock = directory.join("artist-links.lock");
        fs::create_dir_all(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();

        // A symlink at the lock path names its fix instead of wrapping ELOOP.
        let target = directory.join("elsewhere.lock");
        fs::write(&target, b"").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&target, &lock).unwrap();
        let mut cache = Cache::open(file.clone()).unwrap();
        let error = cache.lock(&mut || Ok(())).unwrap_err().to_string();
        assert!(error.contains("not a link"), "{error}");
        assert!(error.contains("remove it"), "{error}");
        fs::remove_file(&lock).unwrap();

        // A non-regular file (directory) at the lock path names remove, not chmod 600.
        fs::create_dir(&lock).unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o700)).unwrap();
        let mut cache = Cache::open(file.clone()).unwrap();
        let error = cache.lock(&mut || Ok(())).unwrap_err().to_string();
        assert!(error.contains("regular file"), "{error}");
        assert!(error.contains("remove it"), "{error}");
        assert!(!error.contains("chmod 600"), "{error}");
        fs::remove_dir(&lock).unwrap();

        // A regular lock file with loose permissions still suggests chmod 600.
        fs::write(&lock, b"").unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o644)).unwrap();
        let mut cache = Cache::open(file).unwrap();
        let error = cache.lock(&mut || Ok(())).unwrap_err().to_string();
        assert!(error.contains("chmod 600"), "{error}");

        fs::remove_dir_all(&directory).unwrap();
    }
}
