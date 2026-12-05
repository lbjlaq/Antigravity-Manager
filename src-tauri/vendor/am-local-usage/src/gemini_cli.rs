//! Gemini CLI v0.72 history records actual usage, not the final chat after rewinds.
use crate::scan::{self, Metered, Row, Stamp};
use crate::types::RecordedTurn;
use crate::{ReadOutcome, ScanBudget, TokenCounts, UsageRoot, UsageSource, UsageTurn};
use cap_std::fs::Dir;
use chrono::DateTime;
use serde::de::{DeserializeSeed, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

const MAX_LEGACY_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Envelope<'a> {
    #[serde(borrow)]
    session_id: Option<&'a RawValue>,
    #[serde(borrow)]
    messages: Option<&'a RawValue>,
    #[serde(rename = "$set", borrow)]
    set: Option<&'a RawValue>,
    #[serde(rename = "$patch", borrow)]
    patch: Option<&'a RawValue>,
    #[serde(rename = "$rewindTo", borrow)]
    rewind: Option<&'a RawValue>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Message<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<&'a RawValue>,
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    #[serde(borrow)]
    timestamp: Option<&'a RawValue>,
    #[serde(borrow)]
    model: Option<&'a RawValue>,
    #[serde(borrow)]
    tokens: Option<&'a RawValue>,
    #[serde(rename = "tokensSummary", borrow)]
    tokens_summary: Option<&'a RawValue>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct RawTokens {
    input: Option<u64>,
    input_tokens: Option<u64>,
    output: Option<u64>,
    output_tokens: Option<u64>,
    cached: Option<u64>,
    cached_tokens: Option<u64>,
    thoughts: Option<u64>,
    tool: Option<u64>,
    total: Option<u64>,
    total_tokens: Option<u64>,
}

impl From<RawTokens> for TokenCounts {
    fn from(t: RawTokens) -> Self {
        let prompt = t.input.or(t.input_tokens);
        let output = t.output.or(t.output_tokens);
        let cached = t.cached.or(t.cached_tokens);
        // Gemini CLI's usage aggregator defaults the optional addends in its
        // derived total, but they remain unknown as separate counters here.
        let total = t.total.or(t.total_tokens).or_else(|| {
            prompt?
                .checked_add(output?)?
                .checked_add(t.thoughts.unwrap_or_default())?
                .checked_add(t.tool.unwrap_or_default())
        });
        Self {
            prompt,
            uncached_prompt: prompt.zip(cached).map(|(i, c)| i.saturating_sub(c)),
            output,
            cached,
            thoughts: t.thoughts,
            tool_prompt: t.tool,
            total,
        }
    }
}

fn parse<'a, T: Deserialize<'a>>(raw: &'a RawValue) -> serde_json::Result<T> {
    // Serde accepts arrays for derived structs. Records here are objects only.
    if !raw.get().starts_with('{') {
        return Err(serde::de::Error::custom("expected an object"));
    }
    serde_json::from_str(raw.get())
}

fn label(raw: Option<&RawValue>) -> Option<String> {
    let value = raw?.get();
    if value.len() > scan::MAX_LABEL_BYTES * 6 + 2 {
        return None;
    }
    let decoded: String = serde_json::from_str(value).ok()?;
    scan::bounded_label(&decoded)?;
    Some(decoded)
}

#[derive(Default)]
struct FileUsage {
    session: Option<String>,
    known: HashMap<String, usize>,
    turns: Vec<(Option<String>, RecordedTurn)>,
    skipped_records: u64,
}

impl FileUsage {
    fn message(&mut self, raw: &RawValue, limit: usize) {
        let Ok(msg) = parse::<Message>(raw) else {
            self.skipped_records += 1;
            return;
        };
        // Older recordings can omit the type. Still reject explicitly
        // non-Gemini records, even if they carry token-like fields.
        if msg.kind.is_some() && label(msg.kind).as_deref() != Some("gemini") {
            return;
        }
        let Some(raw_tokens) = msg.tokens.or(msg.tokens_summary) else {
            return;
        };
        let tokens = match parse::<RawTokens>(raw_tokens) {
            Ok(t) => TokenCounts::from(t),
            Err(_) => {
                self.skipped_records += 1;
                return;
            }
        };
        if tokens == TokenCounts::default() {
            return;
        }
        let Some(time) = label(msg.timestamp).and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
        else {
            self.skipped_records += 1;
            return;
        };
        let id = label(msg.id);
        let turn = RecordedTurn {
            timestamp_ms: time.timestamp_millis(),
            model: label(msg.model),
            tokens,
        };
        if let Some(old) = id.as_ref().and_then(|id| self.known.get(id)) {
            self.turns[*old].1 = turn;
        } else if self.turns.len() < limit {
            if let Some(id) = &id {
                self.known.insert(id.clone(), self.turns.len());
            }
            self.turns.push((id, turn));
        } else {
            self.skipped_records += 1;
        }
    }

    fn messages(&mut self, raw: &RawValue, limit: usize) -> serde_json::Result<()> {
        // Iterate entries instead of allocating a second vector proportional
        // to the number of objects in a checkpoint/legacy document.
        struct Messages<'a>(&'a mut FileUsage, usize);
        impl<'de> Visitor<'de> for Messages<'_> {
            type Value = ();
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a messages array")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
                while let Some(message) = seq.next_element::<&RawValue>()? {
                    self.0.message(message, self.1);
                }
                Ok(())
            }
        }
        struct Seed<'a>(Messages<'a>);
        impl<'de> DeserializeSeed<'de> for Seed<'_> {
            type Value = ();
            fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
                d.deserialize_seq(self.0)
            }
        }
        Seed(Messages(self, limit)).deserialize(&mut serde_json::Deserializer::from_str(raw.get()))
    }

    fn envelope(&mut self, raw: &RawValue, limit: usize) -> serde_json::Result<()> {
        if raw.get().starts_with('[') {
            return self.messages(raw, limit);
        }
        let mut fields: Envelope = parse(raw)?;
        if fields.patch.is_some() || fields.rewind.is_some() {
            return Ok(());
        }
        if let Some(id) = label(fields.session_id) {
            self.session = Some(id);
        }
        if let Some(set) = fields.set {
            let set_fields: Envelope = parse(set)?;
            if let Some(id) = label(set_fields.session_id) {
                self.session = Some(id);
            }
            fields.messages = set_fields.messages.or(fields.messages);
        }
        if let Some(messages) = fields.messages {
            self.messages(messages, limit)?;
        } else if fields.session_id.is_none() && fields.set.is_none() {
            self.message(raw, limit);
        }
        Ok(())
    }

    fn row(&mut self, data: &[u8], limit: usize) {
        if data.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        if serde_json::from_slice::<&RawValue>(data)
            .and_then(|row| self.envelope(row, limit))
            .is_err()
        {
            self.skipped_records += 1;
        }
    }
}

struct Candidate {
    path: PathBuf,
    stamp: Stamp,
    jsonl: bool,
}

fn visit(
    dir: &Dir,
    budget: &mut ScanBudget,
    out: &mut ReadOutcome,
    mut callback: impl FnMut(cap_std::fs::DirEntry, &mut ScanBudget, &mut ReadOutcome),
) {
    match dir.entries() {
        Ok(entries) => {
            for entry in entries {
                if budget.entries == 0 {
                    out.skip_file();
                    return;
                }
                budget.entries -= 1;
                match entry {
                    Ok(entry) => callback(entry, budget, out),
                    Err(_) => out.skip_file(),
                }
            }
        }
        Err(_) => out.skip_file(),
    }
}

fn optional_dir(root: &Dir, path: &Path, out: &mut ReadOutcome) -> Option<Dir> {
    match scan::subdir(root, path) {
        Ok(dir) => Some(dir),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(_) => {
            out.skip_file();
            None
        }
    }
}

fn in_chats(
    dir: &Dir,
    relative: &Path,
    subagent: bool,
    budget: &mut ScanBudget,
    out: &mut ReadOutcome,
    files: &mut Vec<Candidate>,
) {
    visit(dir, budget, out, |entry, budget, out| {
        let name = entry.file_name();
        let path = relative.join(&name);
        let Ok(kind) = entry.file_type() else {
            out.skip_file();
            return;
        };
        if kind.is_symlink() {
            out.skip_file();
            return;
        }
        if kind.is_dir() {
            if !subagent {
                if let Some(child) = optional_dir(dir, Path::new(&name), out) {
                    in_chats(&child, &path, true, budget, out, files);
                }
            }
            return;
        }
        let jsonl = match path.extension().and_then(|v| v.to_str()) {
            Some("jsonl") => true,
            Some("json") if !subagent => false,
            _ => return,
        };
        match Stamp::at(dir, &name) {
            Ok(Some(stamp)) => files.push(Candidate { path, stamp, jsonl }),
            _ => out.skip_file(),
        }
    });
}

fn discover(root: &Dir, budget: &mut ScanBudget, out: &mut ReadOutcome) -> Vec<Candidate> {
    let mut files = Vec::new();
    for storage in [".gemini/tmp", ".cache/.gemini/tmp"] {
        if storage.starts_with(".cache") && !cfg!(target_os = "macos") {
            continue;
        }
        let Some(dir) = optional_dir(root, Path::new(storage), out) else {
            continue;
        };
        visit(&dir, budget, out, |entry, budget, out| {
            match entry.file_type() {
                Ok(ty) if ty.is_dir() => {
                    let chats = Path::new(&entry.file_name()).join("chats");
                    if let Some(chat_dir) = optional_dir(&dir, &chats, out) {
                        in_chats(
                            &chat_dir,
                            &Path::new(storage).join(chats),
                            false,
                            budget,
                            out,
                            &mut files,
                        );
                    }
                }
                Ok(ty) if ty.is_symlink() => out.skip_file(),
                Err(_) => out.skip_file(),
                Ok(_) => {}
            }
        });
    }
    // Prefer JSONL to migrated JSON; within a format prefer newest and use a
    // stable tie-break. Record identity—not file identity—governs this merge.
    files.sort_unstable_by(|a, b| {
        (b.jsonl, b.stamp.modified, &b.path).cmp(&(a.jsonl, a.stamp.modified, &a.path))
    });
    files
}

fn read_file(
    root: &Dir,
    candidate: &Candidate,
    budget: &mut ScanBudget,
    candidate_limit: usize,
) -> io::Result<(FileUsage, bool)> {
    let dir = scan::subdir(root, candidate.path.parent().ok_or_else(scan::invalid)?)?;
    let name = candidate.path.file_name().ok_or_else(scan::invalid)?;
    let file = scan::open_file(&dir, name)?;
    let before = Stamp::file(&file.metadata()?)?;
    if before != candidate.stamp
        || (!candidate.jsonl && (before.len > MAX_LEGACY_BYTES || before.len > budget.bytes))
    {
        return Err(scan::invalid());
    }
    let reader = Metered {
        file: file.into_std(),
        left: &mut budget.bytes,
    }
    .take(before.len);
    let mut output = FileUsage::default();
    let mut failed = false;
    if candidate.jsonl {
        let mut reader = BufReader::new(reader);
        let mut line = Vec::new();
        loop {
            match scan::read_row(&mut reader, &mut line) {
                Ok(Row::Data) => output.row(&line, candidate_limit),
                Ok(Row::Oversize) => output.skipped_records += 1,
                Ok(Row::End) => break,
                Err(_) => {
                    failed = true;
                    break;
                }
            }
        }
    } else if before.len != 0 {
        let mut data = Vec::new();
        reader.take(MAX_LEGACY_BYTES).read_to_end(&mut data)?;
        let row = serde_json::from_slice::<&RawValue>(&data).map_err(|_| scan::invalid())?;
        output
            .envelope(row, candidate_limit)
            .map_err(|_| scan::invalid())?;
    }
    if Stamp::at(&dir, name)? != Some(before) {
        return Err(scan::invalid());
    }
    Ok((output, failed))
}

pub(crate) fn read(root: &UsageRoot, budget: &mut ScanBudget) -> ReadOutcome {
    let mut out = ReadOutcome::new(UsageSource::GeminiCli);
    let dir = match scan::ambient_root(&root.path) {
        Ok(dir) => dir,
        Err(err) if err.kind() == io::ErrorKind::NotFound && !root.explicit => return out,
        Err(_) => {
            out.skip_file();
            return out;
        }
    };
    let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
    let mut largest_session = 0;
    for candidate in discover(&dir, budget, &mut out) {
        if budget.bytes == 0 {
            out.skip_file();
            break;
        }
        // Even with no remaining slots, a later file may contain only duplicates.
        // The final session ID may arrive after the messages. In one file at
        // most `largest_session` distinct IDs can duplicate earlier records.
        // Stage enough candidates to fill the remaining slots after that merge,
        // without exceeding the original turn limit in any one staging buffer.
        let candidate_limit = budget.turns + largest_session;
        let (file, failed) = match read_file(&dir, &candidate, budget, candidate_limit) {
            Ok(parsed) => parsed,
            Err(_) => {
                out.skip_file();
                continue;
            }
        };
        out.skip_records(file.skipped_records);
        if failed {
            out.skip_file();
        }
        let session_key: std::sync::Arc<str> = match &file.session {
            Some(id) => format!("session:{id}").into(),
            // No session ID: use an opaque scan-local ordinal, not a lossy path.
            None => format!("file:{}", out.turns.len()).into(),
        };
        let mut ids = file
            .session
            .filter(|_| !file.turns.is_empty())
            .map(|id| seen.entry(id).or_default());
        for (id, record) in file.turns {
            if let (Some(ids), Some(id)) = (ids.as_deref_mut(), id) {
                if ids.contains(&id) {
                    continue;
                }
                if budget.turns != 0 {
                    ids.insert(id);
                    largest_session = largest_session.max(ids.len());
                }
            }
            if budget.turns == 0 {
                out.skip_records(1);
                continue;
            }
            budget.turns -= 1;
            out.turns.push(UsageTurn {
                session_key: session_key.clone(),
                record,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn deduplication_precedes_the_retained_turn_limit_with_late_session_id() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let chats = home.join(".gemini/tmp/project/chats");
        fs::create_dir_all(&chats).unwrap();
        let message = |id: Option<&str>, total: u64| {
            let mut msg = serde_json::json!({
                "type": "gemini", "timestamp": "2026-12-05T00:00:00Z", "tokens": { "total": total },
            });
            if let Some(id) = id {
                msg["id"] = id.into();
            }
            msg
        };
        let write_jsonl = |name, rows: &[serde_json::Value], mtime_secs| {
            let path = chats.join(name);
            fs::write(
                &path,
                rows.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime_secs))
                .unwrap();
        };
        let session = serde_json::json!({"sessionId":"one"});
        write_jsonl(
            "new.jsonl",
            &[session.clone(), message(Some("duplicate"), 10)],
            200,
        );
        write_jsonl(
            "older.jsonl",
            &[
                message(Some("duplicate"), 99),
                message(None, 20),
                session.clone(),
            ],
            100,
        );
        fs::write(
            chats.join("old.json"),
            serde_json::json!({
                "sessionId": "one", "messages": [
                    message(Some("duplicate"), 98), message(None, 30),
                    message(Some("legacy-only"), 40), message(Some("legacy-only"), 41),
                ],
            })
            .to_string(),
        )
        .unwrap();
        // Same mtime: descending path order makes the duplicate-only file last.
        let old = chats.join("old.json");
        let last = chats.join("last.json");
        fs::write(
            &last,
            serde_json::json!({"sessionId": "one", "messages": [message(Some("legacy-only"), 97)]})
                .to_string(),
        )
        .unwrap();
        for path in [&old, &last] {
            fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(300))
                .unwrap();
        }
        let root = UsageRoot {
            path: home,
            explicit: true,
        };
        let mut budget = ScanBudget {
            turns: 4,
            ..ScanBudget::default()
        };
        let out = read(&root, &mut budget);
        let totals: Vec<_> = out
            .turns
            .iter()
            .map(|t| t.record.tokens.total.unwrap())
            .collect();
        assert_eq!(totals, [10, 20, 30, 41]);
        assert_eq!(budget.turns, 0);
        assert!(!out.partial);
        assert!(out
            .turns
            .iter()
            .all(|t| t.session_key.as_ref() == "session:one"));

        let mut budget = ScanBudget {
            turns: 3,
            ..ScanBudget::default()
        };
        let limited = read(&root, &mut budget);
        let totals: Vec<_> = limited
            .turns
            .iter()
            .map(|t| t.record.tokens.total.unwrap())
            .collect();
        assert_eq!(totals, [10, 20, 30]);
        assert_eq!(budget.turns, 0);
        assert!(limited.partial);
        assert_eq!(limited.skipped_files, 0);
    }
}
