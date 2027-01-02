//! `metadata cover`: another cover for a song that is on the phone.
use crate::engine::execution::track_cover::{self, Options, Outcome};
use anyhow::{Result, ensure};
use clap::Args;
use serde_json::json;
use std::{
    io::{IsTerminal, Write},
    path::PathBuf,
    pin::Pin,
};

#[derive(Args)]
pub(super) struct Request {
    /// The song's number on the phone, from `library list`.
    #[arg(value_parser = super::library_view::parse_id)]
    pub(super) track: u64,
    /// The picture (JPEG, PNG, GIF or BMP).
    #[arg(long)]
    pub(super) cover: PathBuf,
    #[arg(long)]
    pub(super) journal: Option<PathBuf>,
    #[arg(long)]
    pub(super) state_dir: Option<PathBuf>,
    /// Look at the phone and the picture without sending it.
    #[arg(long)]
    pub(super) dry_run: bool,
    /// Send without an interactive confirmation.
    #[arg(long)]
    pub(super) yes: bool,
    #[arg(long, default_value = "rustunes")]
    pub(super) host_name: String,
    #[arg(long, default_value_t = 1800, value_parser = clap::value_parser!(u64).range(1..=1800))]
    pub(super) seconds: u64,
}

/// False when the person said no. On the heap, as `playlist::run`.
pub(super) fn run(
    request: Request,
    engine: &crate::engine::Engine,
) -> Pin<Box<dyn Future<Output = Result<bool>> + '_>> {
    Box::pin(run_command(request, engine))
}

async fn run_command(r: Request, engine: &crate::engine::Engine) -> Result<bool> {
    let cover = super::playlist::read_cover(&r.cover)?;
    let state = r
        .state_dir
        .map(Ok)
        .unwrap_or_else(super::default_state_directory)?;
    let connection = engine.command_options();
    let outcome = track_cover::change(
        Options {
            track: r.track,
            cover: &cover,
            journal: r.journal.as_deref(),
            state: &state,
            host_name: &r.host_name,
            dry_run: r.dry_run,
            connection: &connection,
        },
        &engine.control(r.seconds),
        |title| confirm(title, r.yes),
    )
    .await?;
    let (name, line) = match outcome {
        Outcome::Preview => ("dry_run", "Dry run; nothing was sent."),
        Outcome::Cancelled => ("cancelled", "Cancelled; nothing was sent."),
        Outcome::Applied(_) => ("completed", "The song has its new cover on the phone."),
    };
    if super::machine::enabled() {
        let cover = match outcome {
            Outcome::Applied(cover) => Some(cover.to_string()),
            _ => None,
        };
        super::machine::outcome(name);
        super::machine::report(
            "metadata_cover",
            &json!({"outcome": name, "cover": cover, "message": line}),
        )?;
    } else {
        println!("{line}");
    }
    Ok(outcome != Outcome::Cancelled)
}

fn confirm(title: &str, yes: bool) -> Result<bool> {
    let sending = || {
        if super::machine::enabled() {
            super::machine::phase("metadata", Some("Sending the cover".into()))?;
        }
        Ok(true)
    };
    if yes {
        return sending();
    }
    let prompt = format!("Give {title:?} this cover on the iPhone?");
    if super::machine::enabled() {
        return if super::machine::confirm("send_cover", prompt, json!({"title": title}))? {
            sending()
        } else {
            Ok(false)
        };
    }
    ensure!(
        std::io::stdin().is_terminal(),
        "a noninteractive change requires --yes; use --dry-run to try it"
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
