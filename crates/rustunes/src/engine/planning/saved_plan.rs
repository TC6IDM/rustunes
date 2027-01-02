//! Saved plans are untrusted descriptions. Recompute every decision from the
//! complete snapshot, current sources and journal before accepting one.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    os::unix::fs::MetadataExt,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    engine::planning::additive::{self, Candidate, Decision, Plan},
    engine::planning::artists::{Assigned, Settings},
    engine::planning::collections::CandidateIds,
    engine::planning::source_collection::{self, SelectionOptions, SourceCollection},
    engine::state::journal::{Identity, Journal},
    engine::state::snapshot,
};
use music_protocol::catalogue::identity;

mod unique_json;

pub(super) fn unique_value(bytes: &[u8]) -> Result<Value> {
    Ok(serde_json::from_slice::<unique_json::UniqueJson>(bytes)?.0)
}

pub struct Validated {
    pub plan: Plan,
    pub plan_sha256: [u8; 32],
    pub snapshot: snapshot::Snapshot,
    pub sources: SourceCollection,
    pub identity: Identity,
    pub journal: Option<Journal>,
}

/// Validate a plan without journal recovery or journal-mode changes. Only a
/// later real apply may reopen the journal for transitions and durable writes.
pub fn load_read_only(
    plan_path: &Path,
    snapshot_path: &Path,
    journal_path: &Path,
    artists: &Settings,
) -> Result<Validated> {
    load_with_access(
        plan_path,
        snapshot_path,
        journal_path,
        artists,
        None,
        None,
        false,
    )
}

/// Controlled mixed execution keeps the original deadline through source
/// inspection, managed context derivation and exact saved equality.
pub(crate) fn load_read_only_with_control(
    plan_path: &Path,
    snapshot_path: &Path,
    journal_path: &Path,
    artists: &Settings,
    assigned: Option<&BTreeMap<String, Assigned>>,
    control: &crate::engine::execution::native_insert::Control,
) -> Result<Validated> {
    control.check()?;
    load_with_access(
        plan_path,
        snapshot_path,
        journal_path,
        artists,
        assigned,
        Some(control),
        false,
    )
}

/// Sync's initial cover/source expectations are inspection only. The later
/// actual Apply loader still independently reconstructs and gates execution.
pub(crate) fn load_sync_expectations(
    plan_path: &Path,
    snapshot_path: &Path,
    journal_path: &Path,
    artists: &Settings,
    assigned: Option<&BTreeMap<String, Assigned>>,
) -> Result<Validated> {
    load_with_access(
        plan_path,
        snapshot_path,
        journal_path,
        artists,
        assigned,
        None,
        true,
    )
}

/// `artists` are this run's artist settings, which the plan must have been
/// made under.
fn load_with_access(
    plan_path: &Path,
    snapshot_path: &Path,
    journal_path: &Path,
    artists: &Settings,
    assigned: Option<&BTreeMap<String, Assigned>>,
    control: Option<&crate::engine::execution::native_insert::Control>,
    description_only: bool,
) -> Result<Validated> {
    if let Some(control) = control {
        control.check()?;
    }
    let bytes = read_stable(plan_path)?;
    let saved = serde_json::from_slice::<unique_json::UniqueJson>(&bytes)
        .context("reading saved JSON plan with unique object keys")?
        .0;
    ensure!(
        saved["schema"] == "rustunes.additive-plan"
            && saved["mode"] == "additive_dry_run"
            && saved["phone_deletions"] == 0
            && saved["execution_authorized_by_plan"] == false,
        "unsupported saved plan schema or mode"
    );
    let artists = planned_artists(&saved, artists)?;
    let snapshot = match control {
        Some(control) => snapshot::open_with_control(snapshot_path, control)?,
        None => snapshot::open(snapshot_path)?,
    };
    let library = identity::parse(&snapshot.raw_preferences)?;
    let identity =
        Identity::for_saved_device(snapshot.identity.device_identifier_sha256, &library)?;
    let journal = if journal_path.try_exists()? {
        // Recompute and gate the entire description before any writable open.
        Some(Journal::open_read_only(journal_path, &identity)?)
    } else {
        None
    };
    let scope = &saved["selection"];
    let options = SelectionOptions {
        recursive: scope["recursive"]
            .as_bool()
            .context("missing recursive selection")?,
        include: strings(&scope["include"])?,
        exclude: strings(&scope["exclude"])?,
    };
    let root = Path::new(
        saved["source_root"]
            .as_str()
            .context("missing source root")?,
    );
    ensure!(root.is_absolute(), "saved source root must be absolute");
    let selection = source_collection::select(root, &options)?;
    let mut last = std::time::Instant::now();
    let mut sources = source_collection::inspect_with_progress(&selection, |done, total| {
        if let Some(control) = control {
            control.check()?;
        }
        if done == 0 || done == total || last.elapsed().as_secs() >= 5 {
            crate::engine::observe(crate::engine::Event::Observation(
                crate::engine::Observation::RevalidatingSources { done, total },
            ))?;
            last = std::time::Instant::now();
        }
        Ok(())
    })?;
    let mut candidates = BTreeMap::new();
    let rows = saved["sources"]
        .as_array()
        .context("missing source decisions")?;
    ensure!(rows.len() <= 4096, "saved plan exceeds source bound");
    for row in rows {
        if row["decision"] != "add" {
            continue;
        }
        let name = row["relative_path"]
            .as_str()
            .context("missing source path")?;
        ensure!(
            candidates
                .insert(
                    name.to_owned(),
                    Candidate {
                        ids: CandidateIds {
                            track: pid(&row["track_id"])?,
                            album: Some(group_pid(&row["album"])?),
                            artist: Some(group_pid(&row["artist"])?),
                        },
                        path: row["path"]
                            .as_str()
                            .context("missing destination")?
                            .to_owned(),
                    }
                )
                .is_none(),
            "duplicate addition source"
        );
    }
    sources.apply_plan_options(&super::PlanOptions::from_saved_plan(&saved)?);
    let preserve_existing = match saved.get("preserve_existing_tracks") {
        None => false,
        Some(value) => value
            .as_bool()
            .context("invalid existing-track preservation policy")?,
    };
    match assigned {
        Some(assigned) => sources.apply_assigned_credits(&artists, assigned),
        None => sources.assign_credits(&artists, preserve_existing.then_some(&snapshot.catalog)),
    }
    let evidence = || {
        journal.as_ref().map(|journal| additive::JournalEvidence {
            journal,
            identity: &identity,
        })
    };
    let plan = match control {
        Some(control) => additive::build_from_snapshot_with_control(
            &sources,
            &snapshot,
            evidence(),
            &candidates,
            preserve_existing,
            control,
        )?,
        None => additive::build_from_snapshot(
            &sources,
            &snapshot,
            evidence(),
            &candidates,
            preserve_existing,
        )?,
    };
    if let Some(control) = control {
        control.check()?;
    }
    if description_only {
        ensure_description_recomputed(&plan, &saved)?;
    } else {
        ensure_recomputed(&plan, &saved)?;
    }
    if let Some(control) = control {
        control.check()?;
    }
    Ok(Validated {
        plan,
        plan_sha256: Sha256::digest(&bytes).into(),
        snapshot,
        sources,
        identity,
        journal,
    })
}

/// The artist settings a saved plan was made with, which must still be
/// `current`, this run's: the plan shows what they send, and another setting
/// sends other names.
pub(crate) fn planned_artists(saved: &Value, current: &Settings) -> Result<Settings> {
    let planned: Settings = serde_json::from_value(
        saved
            .get("artists")
            .context("the plan was made by an older version; make a new plan")?
            .clone(),
    )
    .context("this version cannot read the plan's artist settings; make a new plan")?;
    ensure!(
        planned == *current,
        "the artist settings changed after this plan was made (album artist {} and separator {:?} then, {} and {:?} now); make a new plan, or set them back with `rustunes config`",
        planned.album_artist.as_str(),
        planned.separator,
        current.album_artist.as_str(),
        current.separator
    );
    Ok(planned)
}

/// [`planned_artists`] of the plan saved at `path`, before anything else is
/// read or reached.
pub(crate) fn ensure_planned_artists(path: &Path, current: &Settings) -> Result<()> {
    let saved = unique_value(&read_stable(path)?)
        .context("reading saved JSON plan with unique object keys")?;
    planned_artists(&saved, current).map(drop)
}

/// Exact reconstruction is separate from permission to apply a described action.
pub(crate) fn ensure_description_recomputed(plan: &additive::Plan, saved: &Value) -> Result<()> {
    ensure!(
        serde_json::to_value(plan)? == *saved,
        "saved plan differs from current sources, snapshot, journal or planner; generate a new plan"
    );
    Ok(())
}

// The exact-description and independent execution gates run before any connector.
pub(crate) fn ensure_recomputed(plan: &additive::Plan, saved: &Value) -> Result<()> {
    ensure_description_recomputed(plan, saved)?;
    ensure!(
        !plan.has_conflicts(),
        "saved plan contains conflicts; resolve them or select a smaller scope"
    );
    ensure!(
        plan.sources.iter().all(|row| matches!(
            row.decision,
            Decision::Add { .. } | Decision::Update { .. } | Decision::Keep | Decision::Skip { .. }
        )),
        "saved plan contains an unsupported operation"
    );
    Ok(())
}

fn strings(value: &Value) -> Result<BTreeSet<String>> {
    let values = value.as_array().context("missing source selectors")?;
    ensure!(values.len() <= 4096, "source selector bound exceeded");
    let mut result = BTreeSet::new();
    for value in values {
        ensure!(
            result.insert(value.as_str().context("selector must be text")?.to_owned()),
            "duplicate source selector"
        );
    }
    Ok(result)
}

pub fn pid(value: &Value) -> Result<u64> {
    let id = any_pid(value)?;
    ensure!(id >= 1000, "reserved track/group ID");
    Ok(id)
}

/// An album or artist of a new track. Apple's allocator never gives out an ID
/// below 1000, and neither do we, but other programs number what they put on
/// the phone 1, 2, 3, and a group that is there is reused under the ID it has.
fn group_pid(group: &Value) -> Result<u64> {
    if group["status"] == "reused_live" {
        let id = any_pid(&group["id"])?;
        ensure!(id != 0, "a group on the phone cannot have the ID zero");
        return Ok(id);
    }
    pid(&group["id"])
}

fn any_pid(value: &Value) -> Result<u64> {
    let text = value.as_str().context("track/group ID missing")?;
    ensure!(
        text.len() == 16
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "IDs must contain exactly 16 lowercase hexadecimal digits"
    );
    Ok(u64::from_str_radix(text, 16)?)
}

pub(super) fn read_stable(path: &Path) -> Result<Vec<u8>> {
    let before = fs::symlink_metadata(path)?;
    ensure!(
        before.is_file() && before.len() <= 32 * 1024 * 1024,
        "plan must be a bounded nonsymlink regular file"
    );
    let mut file = File::open(path)?;
    let same = |after: fs::Metadata| {
        before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.len() == after.len()
            && before.mtime() == after.mtime()
            && before.mtime_nsec() == after.mtime_nsec()
            && before.ctime() == after.ctime()
            && before.ctime_nsec() == after.ctime_nsec()
            && after.is_file()
    };
    ensure!(same(file.metadata()?), "plan changed while opening");
    let mut bytes = Vec::new();
    (&mut file)
        .take(32 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == before.len()
            && same(file.metadata()?)
            && same(fs::symlink_metadata(path)?),
        "plan changed while reading"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_plan_is_rebuilt_only_under_the_artist_settings_it_was_made_with() {
        // The run's settings are the defaults.
        let current = Settings::default();
        let made = |album_artist: &str, separator: &str| json!({"artists":{"album_artist":album_artist,"separator":separator,"albums":[]}});
        let settings = planned_artists(&made("shared", "; "), &current).unwrap();
        assert_eq!(settings, current);
        let changed =
            |saved: Value| format!("{:#}", planned_artists(&saved, &current).unwrap_err());
        let error = changed(made("tags", "; "));
        assert!(
            error.starts_with("the artist settings changed after this plan was made (album artist tags and separator \"; \" then, shared and \"; \" now)"),
            "{error}"
        );
        assert!(changed(made("shared", " & ")).contains("separator \" & \" then"));
        assert_eq!(
            changed(json!({"schema":"rustunes.additive-plan"})),
            "the plan was made by an older version; make a new plan"
        );
        // A mode this version does not know, as a newer version may write.
        assert!(
            changed(made("both", "; ")).starts_with(
                "this version cannot read the plan's artist settings; make a new plan"
            ),
            "{}",
            changed(made("both", "; "))
        );
    }
    #[test]
    fn saved_descriptions_reject_duplicate_json_keys_at_every_level() {
        for bytes in [
            br#"{"execution_authorized_by_plan":false,"execution_authorized_by_plan":false}"#.as_slice(),
            br#"{"sources":[{"description":{"execution_authorized":false,"execution_authorized":false}}]}"#.as_slice(),
            br#"{"sources":[{"description":{"changed_fields":[{"field":"year","field":"year"}]}}]}"#.as_slice(),
        ] {
            assert!(serde_json::from_slice::<unique_json::UniqueJson>(bytes).is_err());
        }
        assert!(
            serde_json::from_slice::<unique_json::UniqueJson>(
                br#"{"sources":[{"description":{"execution_authorized":false}}]}"#
            )
            .is_ok()
        );
    }

    #[test]
    fn rejects_noncanonical_ids_and_ambiguous_selectors() {
        for value in [
            json!("ABCDEF1234567890"),
            json!("1234"),
            json!("0000000000000001"),
            json!(42),
        ] {
            assert!(pid(&value).is_err());
        }
        assert_eq!(pid(&json!("ffffffffffffffff")).unwrap(), u64::MAX);
        // CopyTrans numbers from 1: fine for a group that is there, not for a new one
        let group = |status: &str, id: &str| group_pid(&json!({"status": status, "id": id}));
        assert_eq!(group("reused_live", "000000000000015d").unwrap(), 349);
        assert!(group("reused_live", "0000000000000000").is_err());
        assert!(group("reused_live", "15d").is_err());
        assert!(group("new_this_source", "000000000000015d").is_err());
        assert!(strings(&json!(["a", "a"])).is_err());
        assert!(strings(&json!([1])).is_err());
    }

    #[test]
    fn load_read_only_rejects_mismatched_artists_before_opening_snapshot() {
        let dir = std::env::temp_dir().join(format!(
            "saved-plan-artists-early-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let plan = dir.join("plan.json");
        fs::write(
            &plan,
            serde_json::to_vec(&json!({
                "schema": "rustunes.additive-plan",
                "mode": "additive_dry_run",
                "phone_deletions": 0,
                "execution_authorized_by_plan": false,
                "artists": { "album_artist": "tags", "separator": "; ", "albums": [] }
            }))
            .unwrap(),
        )
        .unwrap();
        // Snapshot path does not exist; artist mismatch must fail first.
        let error = load_read_only(
            &plan,
            &dir.join("missing-snapshot"),
            &dir.join("missing-journal"),
            &Settings::default(),
        )
        .err()
        .unwrap()
        .to_string();
        assert!(
            error.contains("the artist settings changed after this plan was made"),
            "{error}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
