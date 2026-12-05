pub mod conv_db;
pub mod transcript;

pub fn map_physical_model(m_name: &str) -> String {
    let lower = m_name.to_lowercase();
    if lower.contains("neon") {
        "gemini-4-neon".to_string()
    } else if lower.contains("carbon") {
        "gemini-4-carbon".to_string()
    } else if lower.contains("hydrogen") {
        "gemini-4-hydrogen-high".to_string()
    } else if lower.contains("3.8-flash-high") || lower.contains("flash high") {
        "gemini-3.8-flash-high".to_string()
    } else if lower.contains("3.8-flash-low") || lower.contains("flash low") {
        "gemini-3.8-flash-low".to_string()
    } else if lower.contains("3.8-flash-medium") || lower.contains("flash medium") {
        "gemini-3.8-flash-medium".to_string()
    } else {
        m_name.to_string()
    }
}

mod snapshot;

use crate::scan::{self, Stamp};
use crate::{ReadOutcome, ScanBudget, UsageRoot, UsageSource, UsageTurn};
use cap_std::fs::Dir;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Default)]
struct Session {
    db: Option<Candidate>,
    transcript: Option<Candidate>,
}

struct Candidate {
    /// Relative to the trusted root, never returned in the report.
    path: PathBuf,
    modified: SystemTime,
}

fn choose(slot: &mut Option<Candidate>, path: PathBuf, modified: SystemTime) {
    if slot
        .as_ref()
        .is_none_or(|old| (modified, &path) > (old.modified, &old.path))
    {
        *slot = Some(Candidate { path, modified });
    }
}

fn visit_entries(
    root: &Dir,
    path: &Path,
    budget: &mut ScanBudget,
    out: &mut ReadOutcome,
    mut visit: impl FnMut(&Dir, OsString, &mut ReadOutcome),
) {
    let dir = match scan::subdir(root, path) {
        Ok(dir) => dir,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return,
        Err(_) => {
            out.skip_file();
            return;
        }
    };
    let Ok(entries) = dir.entries() else {
        out.skip_file();
        return;
    };
    for entry in entries {
        if budget.entries == 0 {
            out.skip_file();
            break;
        }
        budget.entries -= 1;
        match entry {
            Ok(entry) => visit(&dir, entry.file_name(), out),
            Err(_) => out.skip_file(),
        }
    }
}

fn discover(
    root: &Dir,
    host: &str,
    budget: &mut ScanBudget,
    out: &mut ReadOutcome,
    sessions: &mut BTreeMap<String, Session>,
) {
    let host = Path::new(".gemini").join(host);
    let conversations = host.join("conversations");
    visit_entries(root, &conversations, budget, out, |dir, name, out| {
        let file = Path::new(&name);
        if file.extension().and_then(|s| s.to_str()) != Some("db") {
            return;
        }
        let Some(id) = file.file_stem().and_then(|s| s.to_str()) else {
            out.skip_file();
            return;
        };
        let Ok(dir) = dir.try_clone() else {
            out.skip_file();
            return;
        };
        let source = snapshot::Source {
            dir,
            name: name.clone(),
        };
        match source.fingerprint() {
            Ok(stamp) => choose(
                &mut sessions.entry(id.to_owned()).or_default().db,
                conversations.join(file),
                stamp.modified(),
            ),
            Err(_) => out.skip_file(),
        }
    });
    let brain = host.join("brain");
    visit_entries(root, &brain, budget, out, |dir, name, out| {
        let Some(id) = name.to_str() else {
            out.skip_file();
            return;
        };
        let logs = Path::new(&name).join(".system_generated").join("logs");
        match scan::subdir(dir, &logs).and_then(|sub| Stamp::at(&sub, "transcript.jsonl".as_ref()))
        {
            Ok(Some(stamp)) => choose(
                &mut sessions.entry(id.to_owned()).or_default().transcript,
                brain.join(logs).join("transcript.jsonl"),
                stamp.modified,
            ),
            Ok(None) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(_) => out.skip_file(),
        }
    });
}

pub(crate) fn read(root: &UsageRoot, budget: &mut ScanBudget) -> [ReadOutcome; 2] {
    let mut outcomes = [
        ReadOutcome::new(UsageSource::Antigravity),
        ReadOutcome::new(UsageSource::Agy),
    ];
    let dir = match scan::ambient_root(&root.path) {
        Ok(dir) => dir,
        Err(err) if !root.explicit && err.kind() == io::ErrorKind::NotFound => return outcomes,
        Err(_) => {
            outcomes.iter_mut().for_each(ReadOutcome::skip_file);
            return outcomes;
        }
    };
    for (out, hosts) in outcomes.iter_mut().zip([
        &["antigravity", "antigravity-ide"][..],
        &["antigravity-cli"][..],
    ]) {
        let mut sessions = BTreeMap::new();
        for host in hosts {
            discover(&dir, host, budget, out, &mut sessions);
        }
        for (id, session) in sessions {
            if budget.turns == 0 || budget.bytes == 0 {
                out.skip_file();
                break;
            }
            let mut recorded = Vec::new();
            if let Some(db) = session.db {
                let parsed = scan::subdir(&dir, db.path.parent().unwrap_or(Path::new("")))
                    .map_err(snapshot::SnapshotError::from)
                    .and_then(|dir| {
                        conv_db::read_recorded(
                            &snapshot::Source {
                                dir,
                                name: db.path.file_name().unwrap_or_default().to_owned(),
                            },
                            budget,
                        )
                    });
                match parsed {
                    Ok(parsed) => {
                        out.skip_records(parsed.skipped_records);
                        recorded = parsed.recorded;
                    }
                    Err(_) => out.skip_file(),
                }
            }
            if recorded.is_empty() {
                if let Some(log) = session.transcript {
                    let parsed = scan::subdir(&dir, log.path.parent().unwrap_or(Path::new("")))
                        .and_then(|dir| {
                            transcript::read_recorded(&dir, "transcript.jsonl".as_ref(), budget)
                        });
                    match parsed {
                        Ok(parsed) => {
                            out.skip_records(parsed.skipped_records);
                            if parsed.read_failed {
                                out.skip_file();
                            }
                            recorded = parsed.turns;
                        }
                        Err(_) => out.skip_file(),
                    }
                }
            }
            budget.turns -= recorded.len();
            let session_key: std::sync::Arc<str> = id.into();
            out.turns
                .extend(recorded.into_iter().map(|record| UsageTurn {
                    session_key: session_key.clone(),
                    record,
                }));
        }
    }
    outcomes
}
