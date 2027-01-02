//! `playlist`: show, make and change playlists on the phone.
use crate::engine::execution::playlist::{self, Change, ListChange, Options, Outcome, Plan};
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use music_protocol::media::artwork::{self, Cover};
use serde_json::json;
use std::{
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    pin::Pin,
};

// Parsed once per run.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
pub(super) enum PlaylistCommand {
    /// Show the phone's playlists with their numbers and songs.
    List {
        /// Read this saved snapshot instead of the phone.
        #[arg(long)]
        snapshot: Option<PathBuf>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        state_dir: Option<PathBuf>,
        #[arg(long, default_value_t = 1800, value_parser = clap::value_parser!(u64).range(1..=1800))]
        seconds: u64,
    },
    /// Make a playlist of songs that are on the phone, in the order given.
    Create {
        name: String,
        #[command(flatten)]
        songs: Songs,
        /// Give it this picture (JPEG, PNG, GIF or BMP) as its cover.
        #[arg(long)]
        cover: Option<PathBuf>,
        #[command(flatten)]
        session: SessionOptions,
    },
    /// Change a playlist a computer put on the phone: its complete list, or songs added at the end or taken out. A song taken out stays on the phone.
    Update {
        /// The playlist's number from `playlist list`, or its name.
        playlist: String,
        #[command(flatten)]
        songs: Songs,
        /// Put this song at the end; repeat for more.
        #[arg(long, value_parser = super::library_view::parse_id, conflicts_with_all = ["track", "tracks_from"])]
        add: Vec<u64>,
        /// Take this song out of the playlist; repeat for more.
        #[arg(long, value_parser = super::library_view::parse_id, conflicts_with_all = ["track", "tracks_from"])]
        remove: Vec<u64>,
        /// Give the playlist this name.
        #[arg(long)]
        rename: Option<String>,
        /// Give it this picture (JPEG, PNG, GIF or BMP) as its cover.
        #[arg(long)]
        cover: Option<PathBuf>,
        #[command(flatten)]
        session: SessionOptions,
    },
}

/// The picture for a playlist's or a song's cover.
pub(super) fn read_cover(path: &Path) -> Result<Cover> {
    const MOST: u64 = 8 << 20;
    let context = || format!("can't use the cover {}", path.display());
    let size = std::fs::metadata(path).with_context(context)?.len();
    ensure!(size <= MOST, "the cover {} is over 8 MB", path.display());
    let image = std::fs::read(path).with_context(context)?;
    let cover = artwork::sent_cover(&image, artwork::MP4_CHECKSUM_HEADER).with_context(context)?;
    ensure!(
        cover.bytes.starts_with(&[0xff, 0xd8]) && cover.bytes.ends_with(&[0xff, 0xd9]),
        "the cover {} isn't a complete JPEG, PNG, GIF or BMP",
        path.display()
    );
    Ok(cover)
}

/// The complete list, in order.
#[derive(Args)]
pub(super) struct Songs {
    /// A song's number on the phone, from `library list`; repeat in the playlist's order.
    #[arg(long, value_parser = super::library_view::parse_id)]
    track: Vec<u64>,
    /// A file with one song number a line, in the playlist's order.
    #[arg(long, conflicts_with = "track")]
    tracks_from: Option<PathBuf>,
}

impl Songs {
    fn read(self) -> Result<Vec<u64>> {
        let Some(path) = self.tracks_from else {
            return Ok(self.track);
        };
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("can't read the song list {}", path.display()))?;
        let tracks = text
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty())
            .map(|(n, line)| {
                super::library_view::parse_id(line.trim())
                    .with_context(|| format!("line {} of {}", n + 1, path.display()))
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(!tracks.is_empty(), "{} names no song", path.display());
        Ok(tracks)
    }
}

#[derive(Args)]
pub(super) struct SessionOptions {
    /// Plan against this saved snapshot instead of the phone (dry runs only).
    #[arg(long, requires = "dry_run")]
    snapshot: Option<PathBuf>,
    #[arg(long)]
    journal: Option<PathBuf>,
    #[arg(long)]
    state_dir: Option<PathBuf>,
    /// Show what would change without sending it.
    #[arg(long)]
    dry_run: bool,
    /// Send without an interactive confirmation.
    #[arg(long)]
    yes: bool,
    #[arg(long, default_value = "rustunes")]
    host_name: String,
    #[arg(long, default_value_t = 1800, value_parser = clap::value_parser!(u64).range(1..=1800))]
    seconds: u64,
}

impl PlaylistCommand {
    /// A saved snapshot is read from this computer alone.
    pub(super) fn reaches_phone(&self) -> bool {
        match self {
            Self::List { snapshot, .. } => snapshot.is_none(),
            Self::Create { session, .. } | Self::Update { session, .. } => {
                session.snapshot.is_none()
            }
        }
    }

    pub(super) fn state_dir(&self) -> Option<&Path> {
        match self {
            Self::List { state_dir, .. } => state_dir.as_deref(),
            Self::Create { session, .. } | Self::Update { session, .. } => {
                session.state_dir.as_deref()
            }
        }
    }
}

/// False when the person said no. On the heap: as part of `dispatch`'s own
/// future it took another command's test over its thread's stack.
pub(super) fn run(
    command: PlaylistCommand,
    engine: &crate::engine::Engine,
) -> Pin<Box<dyn Future<Output = Result<bool>> + '_>> {
    Box::pin(run_command(command, engine))
}

async fn run_command(command: PlaylistCommand, engine: &crate::engine::Engine) -> Result<bool> {
    let state = command
        .state_dir()
        .map(Path::to_path_buf)
        .map(Ok)
        .unwrap_or_else(super::default_state_directory)?;
    let (change, cover, session) = match command {
        PlaylistCommand::List {
            snapshot,
            json,
            seconds,
            ..
        } => {
            let (catalog, found) =
                playlist::list(snapshot.as_deref(), &state, &engine.control(seconds)).await?;
            let songs: Vec<_> = catalog
                .tracks()
                .iter()
                .map(|t| super::library_view::track_json(&catalog, t))
                .collect();
            let document = json!({"covers": true, "song_covers": true, "tracks": songs, "playlists": found.iter().map(|p| json!({
                "playlist_id": id(p.playlist),
                "name": p.name,
                "songs": p.tracks.len(),
                "track_ids": p.tracks.iter().map(|t| id(*t)).collect::<Vec<_>>(),
                "cover": p.cover,
                "can_change": p.fixed.is_none(),
                "reason": p.fixed,
            })).collect::<Vec<_>>()});
            if super::machine::enabled() {
                super::machine::report("playlists", &document)?;
            } else if json {
                println!("{}", serde_json::to_string_pretty(&document)?);
            } else {
                for p in &found {
                    let note = p.fixed.map(|f| format!(" · {f}")).unwrap_or_default();
                    println!(
                        "{} {:>5} songs  {}{note}",
                        id(p.playlist),
                        p.tracks.len(),
                        p.name
                    );
                }
                println!("{} playlists", found.len());
            }
            return Ok(true);
        }
        PlaylistCommand::Create {
            name,
            songs,
            cover,
            session,
        } => {
            let tracks = songs.read()?;
            ensure!(
                !tracks.is_empty(),
                "a new playlist needs songs: give --track or --tracks-from"
            );
            (
                Change::Create { name, tracks },
                cover.as_deref().map(read_cover).transpose()?,
                session,
            )
        }
        PlaylistCommand::Update {
            playlist,
            songs,
            add,
            remove,
            rename,
            cover,
            session,
        } => {
            let cover = cover.as_deref().map(read_cover).transpose()?;
            let tracks = songs.read()?;
            let list = if !tracks.is_empty() {
                ListChange::Replace(tracks)
            } else if add.is_empty() && remove.is_empty() {
                ensure!(
                    rename.is_some() || cover.is_some(),
                    "say what to change: --track or --tracks-from, --add, --remove, --rename or --cover"
                );
                ListChange::Keep
            } else {
                ListChange::Edit { add, remove }
            };
            (
                Change::Update {
                    playlist,
                    rename,
                    list,
                    cover: cover.is_some(),
                },
                cover,
                session,
            )
        }
    };
    let connection = engine.command_options();
    let outcome = playlist::change(
        Options {
            change,
            cover: cover.as_ref(),
            snapshot: session.snapshot.as_deref(),
            journal: session.journal.as_deref(),
            state: &state,
            host_name: &session.host_name,
            dry_run: session.dry_run,
            connection: &connection,
        },
        || engine.control(session.seconds),
        show,
        |plan| confirm(plan, session.yes),
    )
    .await?;
    let (name, line) = match &outcome {
        Outcome::Unchanged => ("nothing_to_do", "Nothing to change.".to_owned()),
        Outcome::Preview => ("dry_run", "Dry run; nothing was sent.".to_owned()),
        Outcome::Cancelled => ("cancelled", "Cancelled; nothing was sent.".to_owned()),
        Outcome::Applied { songs, .. } => (
            "completed",
            format!("The playlist is on the phone: {songs} song(s), read back in the right order."),
        ),
    };
    if super::machine::enabled() {
        super::machine::outcome(name);
        let (playlist, songs, cover) = match &outcome {
            Outcome::Applied {
                playlist,
                songs,
                cover,
            } => (Some(id(*playlist)), *songs, cover.map(|c| c.to_string())),
            _ => (None, 0, None),
        };
        super::machine::report(
            "playlist_write",
            &json!({"outcome": name, "playlist_id": playlist, "songs": songs, "cover": cover, "message": line}),
        )?;
    } else {
        println!("{line}");
    }
    Ok(outcome != Outcome::Cancelled)
}

fn id(number: u64) -> String {
    format!("{number:016x}")
}

fn show(plan: &Plan) -> Result<()> {
    let (added, taken_out) = plan.difference();
    let before = plan.before.as_ref();
    let Some(write) = &plan.write else {
        return Ok(());
    };
    if super::machine::enabled() {
        let ids = |list: &[u64]| list.iter().map(|t| id(*t)).collect::<Vec<_>>();
        return super::machine::report(
            "playlist_plan",
            &json!({
                "playlist_id": id(write.playlist),
                "new": write.new,
                "name": write.name,
                "name_before": before.map(|p| &p.name),
                "songs_before": before.map_or(0, |p| p.tracks.len()),
                "track_ids": ids(&write.tracks),
                "added": ids(&added),
                "taken_out": ids(&taken_out),
            }),
        );
    }
    match before {
        None => println!(
            "New playlist {:?}: {} song(s)",
            write.name,
            write.tracks.len()
        ),
        Some(old) => {
            println!(
                "Playlist {:?}: {} song(s) now, {} afterwards; {} added, {} taken out (they stay on the phone)",
                old.name,
                old.tracks.len(),
                write.tracks.len(),
                added.len(),
                taken_out.len()
            );
            if added.is_empty() && taken_out.is_empty() && old.tracks != write.tracks {
                println!("  The same songs in another order");
            }
            if old.name != write.name {
                println!("  Its new name: {:?}", write.name);
            }
        }
    }
    Ok(())
}

fn confirm(plan: &Plan, yes: bool) -> Result<bool> {
    let Some(write) = &plan.write else {
        return Ok(false);
    };
    let phase = || {
        super::machine::phase(
            "playlist",
            Some("Sending the playlist in one native session".into()),
        )
    };
    if yes {
        if super::machine::enabled() {
            phase()?;
        }
        return Ok(true);
    }
    let prompt = format!(
        "Send playlist {:?} with {} song(s) to the iPhone?",
        write.name,
        write.tracks.len()
    );
    if super::machine::enabled() {
        let yes = super::machine::confirm(
            "send_playlist",
            prompt,
            json!({"songs": write.tracks.len(), "new": write.new}),
        )?;
        if yes {
            phase()?;
        }
        return Ok(yes);
    }
    ensure!(
        std::io::stdin().is_terminal(),
        "a noninteractive change requires --yes; use --dry-run to see it"
    );
    eprint!("{prompt} [y/N] ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}
