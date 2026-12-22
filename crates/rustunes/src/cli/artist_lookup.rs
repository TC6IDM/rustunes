//! `link-artists` in `sync`, `push` and `plan`: the Apple Music lookups run
//! before the phone is reached, so a slow lookup never holds a phone
//! session, and `sync` and `push` then write the IDs they found into the
//! `.m4a` files. A lookup that cannot run is one notice, and the songs go
//! without IDs; only a saved-lookups file that is not private fails a
//! command, as every private state file does.
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use serde_json::json;

use super::{Command, config, machine, notice};
use crate::engine::{
    self, Event,
    planning::{
        artist_links::{
            self, AppleMusicArtistId, ArtistSongs, FoundBy, Outcome, Resolution, Step,
            cache::{Cache, Trouble},
        },
        source_collection,
    },
};

/// This run's answers.
pub(super) struct Linked {
    pub(super) artists: Vec<ArtistSongs>,
    pub(super) resolution: Resolution,
}

impl Linked {
    pub(super) fn ids(&self) -> BTreeMap<String, AppleMusicArtistId> {
        self.resolution.ids()
    }
}

/// The source directory and selection a command plans from.
fn sources(command: &Command) -> Result<Option<(PathBuf, source_collection::SelectionOptions)>> {
    Ok(match command {
        Command::Sync { recursive, .. } => Some((
            config::library()?,
            source_collection::SelectionOptions {
                recursive: *recursive,
                ..Default::default()
            },
        )),
        Command::Push {
            path,
            recursive,
            include,
            exclude,
            ..
        }
        | Command::Plan {
            path,
            recursive,
            include,
            exclude,
            ..
        } => Some((
            match path {
                Some(path) => path.clone(),
                None => config::library()?,
            },
            source_collection::SelectionOptions {
                recursive: *recursive,
                include: include.iter().cloned().collect(),
                exclude: exclude.iter().cloned().collect(),
            },
        )),
        _ => None,
    })
}

/// Look the command's album artists up, when `link-artists` is on and the
/// command plans additions. `None` when it is off: nothing is read or sent.
/// `convert_flac` and `artist_settings` are the settings `run_parsed` read.
pub(super) async fn before_phone(
    command: &Command,
    state: Option<PathBuf>,
    convert_flac: bool,
    artist_settings: Option<&engine::ArtistSettings>,
    emit: impl for<'a> Fn(Event<'a>) -> Result<()> + Send + Sync + 'static,
) -> Result<Option<Linked>> {
    // Only the commands that plan additions read the settings, so one this
    // version cannot use stops none of the others, `config` included.
    if !super::adds_songs(command) {
        return Ok(None);
    }
    let Some(settings) = config::artist_links()? else {
        return Ok(None);
    };
    let artist_settings = match artist_settings {
        Some(artist_settings) => artist_settings.clone(),
        None => config::artists()?,
    };
    let Some((path, options)) = sources(command)? else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || {
        let emit = std::sync::Arc::new(emit);
        let observer = std::sync::Arc::clone(&emit);
        engine::with_observer(
            move |event| observer(event),
            || {
                let selection = source_collection::select(&path, &options)?;
                let mut last = Instant::now();
                let mut sources =
                    source_collection::inspect_with_progress(&selection, |done, total| {
                        if done == 0 || done == total || last.elapsed().as_secs() >= 5 {
                            emit(Event::InspectingSources { done, total })?;
                            last = Instant::now();
                        }
                        Ok(())
                    })?;
                sources.assign_credits(&artist_settings, None);
                let artists = artist_links::songs(&sources, convert_flac);
                let mut cache = match &state {
                    Some(state) => Cache::open(artist_links::cache::path(state))?,
                    None => Cache::default(),
                };
                report_cache_trouble(&cache)?;
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let mut shown = Instant::now();
                let resolution = artist_links::resolve(
                    &artists,
                    &settings.country,
                    &settings.overrides,
                    &mut cache,
                    &mut artist_links::apple_music::AppleMusic::new(),
                    &mut artist_links::Clock::default(),
                    now,
                    &mut |step| show(step, &mut shown),
                )?;
                summarise(&resolution)?;
                Ok(Some(Linked {
                    artists,
                    resolution,
                }))
            },
        )
    })
    .await
    .context("artist lookup task failed")?
}

/// Drop what earlier lookups found for `name`, so the next run looks it up
/// again, with the lookup lock held so no run saves over it. Whether they
/// had found anything.
pub(super) fn forget_lookup(name: &str) -> Result<bool> {
    let state = super::default_state_directory()?;
    let file = artist_links::cache::path(&state);
    let mut cache = Cache::open(file.clone())?;
    cache.lock(&mut report_waiting)?;
    report_cache_trouble(&cache)?;
    ensure!(
        cache.saves(),
        "the saved Apple Music artist lookups in {} could not be read, so what they hold for {name} could not be dropped; remove the file to look every artist up again",
        file.display()
    );
    let forgot = cache.forget(name);
    cache
        .save()
        .with_context(|| format!("dropping the earlier lookup of {name}"))?;
    Ok(forgot)
}

/// One notice for what opening or locking the saved lookups found wrong with
/// their file, if anything.
fn report_cache_trouble(cache: &Cache) -> Result<()> {
    match &cache.trouble {
        None => Ok(()),
        Some(trouble) => emit_trouble(trouble),
    }
}

fn emit_trouble(trouble: &Trouble) -> Result<()> {
    match trouble {
        Trouble::Damaged { kept } => notice(
            "artist_lookups_damaged",
            machine::Level::Warning,
            format!(
                "The saved Apple Music artist lookups could not be read; rustunes kept the file as {} and looks the artists up again.",
                kept.display()
            ),
            json!({"kept": kept}),
        ),
        Trouble::Unreadable { error } => notice(
            "artist_lookups_unreadable",
            machine::Level::Warning,
            "The saved Apple Music artist lookups could not be read, so this run keeps none of its answers (the log says why).",
            json!({"error": error}),
        ),
    }
}

/// The line said while another run looks artists up and this one waits.
fn report_waiting() -> Result<()> {
    notice(
        "artist_lookup_waiting",
        machine::Level::Info,
        "Another rustunes run is looking up artists on Apple Music; waiting for it to finish.",
        json!({}),
    )
}

/// About `estimate`, in whole minutes, for a person.
fn minutes(estimate: Duration) -> String {
    match estimate.as_secs().div_ceil(60) {
        0 | 1 => "about a minute".into(),
        n => format!("about {n} minutes"),
    }
}

fn show(step: Step<'_>, shown: &mut Instant) -> Result<()> {
    match step {
        Step::Starting { artists, estimate } => {
            let line = if estimate > Duration::from_secs(60) {
                format!(
                    "Looking up {artists} album artists on Apple Music. Apple allows about 20 requests a minute, so this takes {}.",
                    minutes(estimate)
                )
            } else {
                format!("Looking up {artists} album artists on Apple Music.")
            };
            if machine::enabled() {
                machine::phase(
                    "artist_lookup",
                    Some("Looking up album artists on Apple Music".into()),
                )?;
            }
            notice(
                "artist_lookup",
                machine::Level::Info,
                line,
                json!({"artists": artists, "estimate_seconds": estimate.as_secs()}),
            )?;
            *shown = Instant::now();
        }
        Step::LookingUp {
            done,
            total,
            artist,
        } => {
            if machine::enabled() {
                machine::progress(
                    machine::Progress::new("artist_lookup", "artists", done, Some(total))
                        .current(json!({"album_artist": artist})),
                )?;
            } else if done > 0 && shown.elapsed() >= Duration::from_secs(15) {
                eprintln!("Looking up artists on Apple Music ({done} of {total})…");
                *shown = Instant::now();
            }
        }
        Step::Finished { total } => {
            if machine::enabled() {
                machine::progress(machine::Progress::new(
                    "artist_lookup",
                    "artists",
                    total,
                    Some(total),
                ))?;
            }
        }
        Step::Waiting => report_waiting()?,
        Step::CacheTrouble(trouble) => emit_trouble(trouble)?,
        Step::SlowingDown { wait } => notice(
            "artist_lookup_slowed",
            machine::Level::Info,
            "Apple Music asked rustunes to slow down; trying again in a minute.",
            json!({"wait_seconds": wait.as_secs()}),
        )?,
    }
    Ok(())
}

/// One line on what the lookups came to, and one on why they stopped, if
/// they did; the detail is in the log and the JSON.
fn summarise(resolution: &Resolution) -> Result<()> {
    let count = |f: fn(&Outcome) -> bool| resolution.artists.values().filter(|o| f(o)).count();
    let linked = count(|o| matches!(o, Outcome::Linked { .. }));
    let not_found = count(|o| matches!(o, Outcome::NotFound));
    let unclear = count(|o| matches!(o, Outcome::Unclear { .. }));
    let skipped = count(|o| matches!(o, Outcome::NotLookedUp));
    for (artist, outcome) in &resolution.artists {
        tracing::info!(artist, outcome = ?outcome, "artist link");
    }
    if let Some(failure) = &resolution.failure {
        notice(
            "artist_lookup_stopped",
            machine::Level::Warning,
            format!(
                "Apple Music could not be asked about {skipped} album artists this time, so their new songs go without an artist ID. rustunes tries again next time."
            ),
            json!({"not_looked_up": skipped, "error": failure}),
        )?;
    }
    if resolution.artists.is_empty() {
        return Ok(());
    }
    let mut parts = vec![format!("{linked} linked")];
    if not_found > 0 {
        parts.push(format!("{not_found} not found"));
    }
    if unclear > 0 {
        parts.push(format!("{unclear} unclear"));
    }
    notice(
        "artist_links",
        machine::Level::Info,
        format!("Apple Music artists: {}.", parts.join(", ")),
        json!({"linked": linked, "not_found": not_found, "unclear": unclear, "not_looked_up": skipped, "requests": resolution.requests}),
    )
}

/// `plan`'s list: each album artist and what it gets.
pub(super) fn list(linked: &Linked) -> Result<()> {
    if machine::enabled() {
        let artists: Vec<_> = linked
            .resolution
            .artists
            .iter()
            .map(|(name, outcome)| {
                let mut entry = serde_json::to_value(outcome).unwrap_or_default();
                entry["album_artist"] = json!(name);
                entry
            })
            .collect();
        return machine::report("artist_links", &json!({"artists": artists}));
    }
    if linked.resolution.artists.is_empty() {
        return Ok(());
    }
    println!("Apple Music artist links:");
    for (name, outcome) in &linked.resolution.artists {
        let what = match outcome {
            Outcome::Linked {
                apple_music_artist_id,
                from,
            } => format!(
                "{apple_music_artist_id} ({})",
                match from {
                    FoundBy::Setting => "set by hand",
                    FoundBy::Tag => "from the songs' tags",
                    FoundBy::Saved => "found earlier",
                    FoundBy::AppleMusic => "found now",
                }
            ),
            Outcome::Never => "never linked (set by hand)".into(),
            Outcome::NotFound => "not found".into(),
            Outcome::Unclear {
                apple_music_artist_ids,
            } => format!(
                "unclear: {}; set one with `rustunes config artist-link`",
                apple_music_artist_ids
                    .iter()
                    .map(AppleMusicArtistId::to_string)
                    .collect::<Vec<_>>()
                    .join(" or ")
            ),
            Outcome::NotLookedUp => "not looked up this time".into(),
        };
        println!("  {name}: {what}");
    }
    Ok(())
}

/// After `sync` or `push`: write each looked-up ID into the album artist's
/// own `.m4a` songs that have none, so it is not looked up again. A file
/// that cannot be written is logged and left as it was.
pub(super) fn write_tags(linked: &Linked) -> Result<()> {
    let writes = artist_links::tags_to_write(&linked.artists, &linked.resolution);
    if writes.is_empty() {
        return Ok(());
    }
    let total = writes.len();
    let line = format!("Writing Apple Music artist IDs into {total} .m4a files…");
    if machine::enabled() {
        machine::phase("artist_tags", Some(line))?;
    } else {
        eprintln!("{line}");
    }
    let mut failed = Vec::new();
    for (done, (song, id)) in writes.into_iter().enumerate() {
        if machine::enabled() {
            machine::progress(
                machine::Progress::new("artist_tags", "files", done, Some(total))
                    .current(json!({"path": song.relative_path})),
            )?;
        }
        if let Err(error) = write_tag(&song.path, id) {
            tracing::warn!(path = song.relative_path, error = %format!("{error:#}"), "artist ID not written");
            failed.push(json!({"path": song.relative_path, "error": format!("{error:#}")}));
        }
    }
    if machine::enabled() {
        machine::progress(machine::Progress::new(
            "artist_tags",
            "files",
            total,
            Some(total),
        ))?;
    }
    let written = total - failed.len();
    if failed.is_empty() {
        notice(
            "artist_tags_written",
            machine::Level::Info,
            format!("Wrote the Apple Music artist ID into {written} .m4a files."),
            json!({"written": written}),
        )
    } else {
        notice(
            "artist_tags_not_written",
            machine::Level::Warning,
            format!(
                "Wrote the Apple Music artist ID into {written} .m4a files; {} could not be changed and stay as they were (the log says why).",
                failed.len()
            ),
            json!({"written": written, "failed": failed}),
        )
    }
}

/// Add `id` as the `atID` of the `.m4a` file at `path`: the new bytes go to
/// a private file beside it, which replaces it only if the file is still the
/// one read. The edit itself proves it changes nothing else
/// (`artist_id::insert`).
fn write_tag(path: &Path, id: AppleMusicArtistId) -> Result<()> {
    let max_bytes = music_protocol::protocol::transfer::MAX_AUDIO;
    let before = fs::symlink_metadata(path)?;
    ensure!(
        before.file_type().is_file(),
        "not a regular file (a symlink or something else)"
    );
    ensure!(before.nlink() == 1, "the file has other hard links");
    ensure!(
        before.len() <= max_bytes,
        "the file is larger than {max_bytes} bytes"
    );
    let mut source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let opened = source.metadata()?;
    ensure!(
        music_protocol::media::held_source::same_file(&before, &opened) && opened.nlink() == 1,
        "the file changed while opening it"
    );
    let mut bytes = Vec::with_capacity(before.len() as usize);
    (&mut source).take(max_bytes + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == before.len(),
        "the file changed while reading it"
    );
    let edited = music_protocol::media::artist_id::insert(&bytes, id)?;
    let directory = path.parent().context("the file has no directory")?;
    let name = path.file_name().context("the file has no name")?;
    let temporary = directory.join(format!(
        ".{}.rustunes-{}",
        name.to_string_lossy(),
        std::process::id()
    ));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temporary)?;
        file.write_all(&edited)?;
        file.set_permissions(fs::Permissions::from_mode(before.mode() & 0o7777))?;
        file.sync_all()?;
        let now = fs::symlink_metadata(path)?;
        ensure!(
            music_protocol::media::held_source::same_file(&before, &now) && now.nlink() == 1,
            "the file changed while its artist ID was added"
        );
        fs::rename(&temporary, path)?;
        File::open(directory)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_tag_replaces_the_file_whole_and_keeps_its_mode() {
        let directory =
            std::env::temp_dir().join(format!("rustunes-artist-tag-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("song.m4a");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../music-protocol/tests/fixtures/tone-alac.m4a"),
            &path,
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let first = AppleMusicArtistId::new(123).unwrap();
        let second = AppleMusicArtistId::new(456).unwrap();
        write_tag(&path, first).unwrap();
        assert_eq!(
            music_protocol::media::artist_id::read(&path).unwrap(),
            Some(first)
        );
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o640);
        // An ID already there stays, and nothing is left beside the file.
        assert!(write_tag(&path, second).is_err());
        assert_eq!(
            music_protocol::media::artist_id::read(&path).unwrap(),
            Some(first)
        );
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        fs::remove_dir_all(&directory).unwrap();
        assert!(minutes(Duration::from_secs(30)).contains("a minute"));
        assert_eq!(minutes(Duration::from_secs(290)), "about 5 minutes");
    }

    #[test]
    fn write_tag_refuses_symlinks_hard_links_and_oversized_files() {
        let directory =
            std::env::temp_dir().join(format!("rustunes-artist-tag-guards-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../music-protocol/tests/fixtures/tone-alac.m4a");
        let id = AppleMusicArtistId::new(123).unwrap();

        // Symlink is refused and leaves its target untouched.
        let target = directory.join("target.m4a");
        let link = directory.join("link.m4a");
        fs::copy(&fixture, &target).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(write_tag(&link, id).is_err());
        assert_eq!(
            music_protocol::media::artist_id::read(&target).unwrap(),
            None
        );

        // Hard-linked file (nlink > 1) is refused and stays untouched.
        let linked = directory.join("hardlink.m4a");
        fs::hard_link(&target, &linked).unwrap();
        assert!(write_tag(&target, id).is_err());
        assert_eq!(
            music_protocol::media::artist_id::read(&target).unwrap(),
            None
        );

        // Oversized file (> MAX_AUDIO) is refused upfront without reading it.
        let oversized = directory.join("huge.m4a");
        let file = File::create(&oversized).unwrap();
        file.set_len(music_protocol::protocol::transfer::MAX_AUDIO + 1)
            .unwrap();
        let error = write_tag(&oversized, id).unwrap_err().to_string();
        assert!(error.contains("larger than"), "{error}");

        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn write_tags_leaves_profile_skipped_m4a_of_a_linked_artist_untouched() {
        let directory = std::env::temp_dir().join(format!(
            "rustunes-skipped-m4a-write-tags-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let fixtures =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../music-protocol/tests/fixtures");
        let valid_path = directory.join("valid.m4a");
        fs::copy(fixtures.join("tone-aac.m4a"), &valid_path).unwrap();
        let mut skipped_bytes = fs::read(fixtures.join("tone-alac.m4a")).unwrap();
        let needle = b"Format album";
        let pos = skipped_bytes
            .windows(needle.len())
            .position(|w| w == needle)
            .expect("fixture contains album text");
        skipped_bytes[pos..pos + needle.len()].fill(b' ');
        let skipped_path = directory.join("skipped.m4a");
        fs::write(&skipped_path, &skipped_bytes).unwrap();

        let selection = source_collection::select(&directory, &Default::default()).unwrap();
        let sources = source_collection::inspect(&selection).unwrap();
        let artists = artist_links::songs(&sources, false);
        assert_eq!(artists.len(), 1);
        let artist_name = artists[0].album_artist.clone();
        let id = AppleMusicArtistId::new(42).unwrap();
        let mut resolution = Resolution::default();
        resolution.artists.insert(
            artist_name.clone(),
            Outcome::Linked {
                apple_music_artist_id: id,
                from: FoundBy::Saved,
            },
        );
        resolution.found_by_lookup.insert(artist_name);
        let linked = Linked {
            artists,
            resolution,
        };
        write_tags(&linked).unwrap();

        assert_eq!(
            music_protocol::media::artist_id::read(&valid_path).unwrap(),
            Some(id)
        );
        assert_eq!(
            fs::read(&skipped_path).unwrap(),
            skipped_bytes,
            "profile-skipped .m4a of the same artist must stay untouched"
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn write_tags_leaves_duplicate_audio_m4a_files_untouched() {
        let directory = std::env::temp_dir().join(format!(
            "rustunes-dup-m4a-write-tags-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let fixtures =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../music-protocol/tests/fixtures");
        let alac_bytes = fs::read(fixtures.join("tone-alac.m4a")).unwrap();
        let aac_bytes = fs::read(fixtures.join("tone-aac.m4a")).unwrap();
        let dup_a = directory.join("dup-a.m4a");
        let dup_b = directory.join("dup-b.m4a");
        let unique = directory.join("unique.m4a");
        fs::write(&dup_a, &alac_bytes).unwrap();
        fs::write(&dup_b, &alac_bytes).unwrap();
        fs::write(&unique, &aac_bytes).unwrap();

        let selection = source_collection::select(&directory, &Default::default()).unwrap();
        let sources = source_collection::inspect(&selection).unwrap();
        let artists = artist_links::songs(&sources, false);
        assert_eq!(artists.len(), 1);
        let artist_name = artists[0].album_artist.clone();
        let id = AppleMusicArtistId::new(42).unwrap();
        let mut resolution = Resolution::default();
        resolution.artists.insert(
            artist_name.clone(),
            Outcome::Linked {
                apple_music_artist_id: id,
                from: FoundBy::Saved,
            },
        );
        resolution.found_by_lookup.insert(artist_name);
        let linked = Linked {
            artists,
            resolution,
        };
        write_tags(&linked).unwrap();

        assert_eq!(
            music_protocol::media::artist_id::read(&unique).unwrap(),
            Some(id)
        );
        assert_eq!(fs::read(&dup_a).unwrap(), alac_bytes);
        assert_eq!(fs::read(&dup_b).unwrap(), alac_bytes);
        fs::remove_dir_all(&directory).unwrap();
    }
}
