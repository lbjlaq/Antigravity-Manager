use am_local_usage::{
    collect, SourceStatus, TokenCounts, UsageRange, UsageRoot, UsageRoots, UsageSource,
};
use chrono::{DateTime, Utc};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

fn temp() -> (tempfile::TempDir, UsageRoots) {
    let temp = tempfile::tempdir().unwrap();
    let roots = UsageRoots {
        gemini_home: Some(UsageRoot {
            path: temp.path().to_owned(),
            explicit: true,
        }),
        ..UsageRoots::default()
    };
    (temp, roots)
}

fn fixture(root: &Path, name: &str, contents: &str) -> PathBuf {
    let path = root.join(".gemini/tmp/project/chats").join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, contents).unwrap();
    path
}

#[test]
fn shared_transcript_ignores_legacy_only_fields() {
    let (dir, mut roots) = temp();
    roots.antigravity_home = roots.gemini_home.take();
    let logs = dir
        .path()
        .join(".gemini/antigravity-ide/brain/demo/.system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(logs.join("transcript.jsonl"), r#"{"type":"PLANNER_RESPONSE","created_at":"2026-11-01T04:00:00Z","status":3,"tool_calls":{"old_format":true},"input_tokens":5,"cache_read_tokens":0,"output_tokens":3}"#).unwrap();
    let report = collect(&roots, UsageRange::default(), &Utc).unwrap();
    let desktop = &report.sources[0];
    assert_eq!(desktop.status, SourceStatus::Complete);
    assert_eq!(desktop.summary.tokens.total, Some(8));
}

fn stamp(time: &str) -> i64 {
    DateTime::parse_from_rfc3339(time)
        .unwrap()
        .timestamp_millis()
}

#[test]
fn gemini_history_uses_latest_usage_once_without_rewind_subtraction() {
    let (dir, roots) = temp();
    fixture(
        dir.path(),
        "session-main.json",
        r#"{"sessionId":"main","messages":[
        {"id":"turn","type":"gemini","timestamp":"2026-11-01T04:00:00Z","model":"gemini-pro","tokens":{"input":100,"output":10,"cached":65,"thoughts":5,"tool":2,"total":117}},
        {"id":"legacy-only","type":"gemini","timestamp":"2026-11-02T04:00:00Z","model":"legacy","tokensSummary":{"inputTokens":10,"outputTokens":4,"cachedTokens":0,"totalTokens":14}}
    ]}"#,
    );
    fixture(
        dir.path(),
        "session-main.jsonl",
        r#"{"sessionId":"main","startTime":"2030-01-01T00:00:00Z"}
{"id":"turn","type":"gemini","timestamp":"2026-11-01T04:00:00Z","model":"gemini-pro","tokens":{"input":100,"output":20,"cached":65,"thoughts":5,"tool":2,"total":127}}
{"$set":{"messages":[{"id":"turn","type":"gemini","timestamp":"2026-11-01T04:00:00Z","model":"gemini-pro","tokens":{"input":100,"output":30,"cached":65,"thoughts":5,"tool":2,"total":137}}]}}
{"id":"turn","type":"gemini","timestamp":"2026-11-01T04:00:00Z","model":"gemini-pro"}
{"$rewindTo":"turn"}
{"$patch":{"removeIds":["turn"],"orderIds":["turn"]}}
{"id":"user","type":"user","timestamp":"2026-11-01T04:00:00Z","tokens":{"total":999}}
{"id":"tool","type":"tool","timestamp":"2026-11-01T04:00:00Z","tokens":{"total":999}}
{"id":"system","type":"system","timestamp":"2026-11-01T04:00:00Z","tokens":{"total":999}}
{"id":"torn"#,
    );
    fixture(
        dir.path(),
        "main/sub.jsonl",
        r#"{"$set":{"sessionId":"child"}}
{"id":"turn","type":"gemini","timestamp":"2026-11-02T05:00:00Z","model":"lite","tokens":{"total":8}}"#,
    );

    let range = UsageRange {
        end_ts_ms: Some(stamp("2026-11-02T00:00:00Z")),
        ..UsageRange::default()
    };
    let report = collect(&roots, range, &Utc).unwrap();
    assert_eq!(
        report.sources.iter().map(|s| s.source).collect::<Vec<_>>(),
        vec![
            UsageSource::Antigravity,
            UsageSource::Agy,
            UsageSource::GeminiCli
        ]
    );
    assert_eq!(report.sources[0].status, SourceStatus::Unconfigured);
    let gemini = &report.sources[2];
    assert_eq!(gemini.status, SourceStatus::Partial);
    assert_eq!(gemini.skipped_records, 1);
    assert_eq!(
        (gemini.summary.recorded_turns, gemini.summary.sessions),
        (1, 1)
    );
    assert_eq!(
        gemini.summary.tokens,
        TokenCounts {
            prompt: Some(100),
            uncached_prompt: Some(35),
            output: Some(30),
            cached: Some(65),
            thoughts: Some(5),
            tool_prompt: Some(2),
            total: Some(137),
        }
    );
    let full = collect(&roots, UsageRange::default(), &Utc).unwrap();
    let gemini = &full.sources[2];
    assert_eq!(
        (gemini.summary.recorded_turns, gemini.summary.sessions),
        (3, 2)
    );
    assert_eq!(gemini.summary.tokens.total, Some(159));
    assert_eq!(
        gemini
            .models
            .iter()
            .map(|m| m.model.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("gemini-pro"), Some("legacy"), Some("lite")]
    );
    assert_eq!(gemini.daily[1].summary.sessions, 2);
}

#[test]
fn legacy_array_retains_model_messages() {
    let (dir, roots) = temp();
    fixture(
        dir.path(),
        "array.json",
        r#"[
        {"id":"turn","type":"gemini","timestamp":"2026-11-01T04:00:00Z","tokens":{"total":4}},
        {"id":"turn","type":"gemini","timestamp":"2026-11-01T04:00:00Z","tokens":{"total":9}}
    ]"#,
    );
    let report = collect(&roots, UsageRange::default(), &Utc).unwrap();
    let gemini = &report.sources[2];
    assert_eq!(gemini.status, SourceStatus::Complete);
    assert_eq!(
        (gemini.summary.recorded_turns, gemini.summary.sessions),
        (1, 1)
    );
    assert_eq!(gemini.summary.tokens.total, Some(9));
}

#[test]
fn explicit_zero_and_missing_total_are_distinct() {
    let (dir, roots) = temp();
    fixture(
        dir.path(),
        "session.jsonl",
        r#"{"id":"zero","type":"gemini","timestamp":"2026-11-01T04:00:00Z","model":"a","tokens":{"input":100,"output":30,"cached":120,"thoughts":5,"tool":2,"total":0}}
{"id":"derive","type":"gemini","timestamp":"2026-11-01T04:00:00Z","model":"b","tokens":{"input":100,"output":30,"cached":120,"thoughts":5,"tool":2}}"#,
    );
    let report = collect(&roots, UsageRange::default(), &Utc).unwrap();
    let models = &report.sources[2].models;
    assert_eq!(models[0].summary.tokens.uncached_prompt, Some(0));
    assert_eq!(models[0].summary.tokens.total, Some(0));
    assert_eq!(models[1].summary.tokens.total, Some(137));
}

#[test]
fn gemini_legacy_total_defaults_missing_thoughts_and_tool_only_for_the_sum() {
    let (dir, roots) = temp();
    // Gemini CLI v0.72.0's usageAggregator regression (2026-11-01, session B).
    fixture(
        dir.path(),
        "session-b.jsonl",
        r#"{"sessionId":"sess-b","projectHash":"hash"}
{"id":"msg-b1","type":"gemini","timestamp":"2026-11-01T18:00:00.000Z","tokensSummary":{"inputTokens":40,"outputTokens":10,"cachedTokens":5},"model":"gemini-2.5-pro"}"#,
    );
    let report = collect(&roots, UsageRange::default(), &Utc).unwrap();
    let gemini = &report.sources[2];
    assert_eq!(gemini.status, SourceStatus::Complete);
    assert_eq!(
        gemini.summary.tokens,
        TokenCounts {
            prompt: Some(40),
            uncached_prompt: Some(35),
            output: Some(10),
            cached: Some(5),
            thoughts: None,
            tool_prompt: None,
            total: Some(50),
        }
    );
}

#[test]
fn gemini_records_with_no_type_are_counted_without_accepting_other_types() {
    let (dir, roots) = temp();
    fixture(
        dir.path(),
        "untyped.jsonl",
        r#"{"sessionId":"one"}
{"id":"legacy","timestamp":"2026-11-01T04:00:00Z","tokensSummary":{"totalTokens":50}}
{"$set":{"messages":[{"id":"modern","timestamp":"2026-11-01T05:00:00Z","tokens":{"total":25}},{"id":"user","type":"user","timestamp":"2026-11-01T05:00:00Z","tokens":{"total":999}}]}}
{"id":"no-usage","timestamp":"2026-11-01T06:00:00Z","content":"not a usage record"}"#,
    );
    let report = collect(&roots, UsageRange::default(), &Utc).unwrap();
    let gemini = &report.sources[2];
    assert_eq!(gemini.status, SourceStatus::Complete);
    assert_eq!(
        (gemini.summary.recorded_turns, gemini.summary.sessions),
        (2, 1)
    );
    assert_eq!(gemini.summary.tokens.total, Some(75));
}

#[test]
fn missing_field_keeps_bucket_unknown() {
    let (dir, roots) = temp();
    let msg =
        r#"{"id":"same","type":"gemini","timestamp":"2026-11-01T04:00:00Z","tokens":{"input":10}}"#;
    fixture(dir.path(), "a.jsonl", msg);
    fixture(dir.path(), "b.jsonl", &format!("{msg}\n{{\"type\":\"gemini\",\"timestamp\":\"2026-11-01T04:00:00Z\",\"tokens\":{{\"total\":0}}}}"));
    let report = collect(&roots, UsageRange::default(), &Utc).unwrap();
    let gemini = &report.sources[2];
    assert_eq!(gemini.status, SourceStatus::Complete);
    assert_eq!(
        (gemini.summary.recorded_turns, gemini.summary.sessions),
        (3, 2)
    );
    assert_eq!(gemini.summary.tokens.prompt, None);
    assert_eq!(gemini.summary.tokens.total, None);
    assert_eq!(gemini.daily[0].summary.tokens.total, None);
    assert_eq!(gemini.models[0].summary.tokens.total, None);
}

#[test]
fn partial_scan_keeps_valid_neighbors() {
    let (dir, roots) = temp();
    let msg = r#"{"type":"gemini","timestamp":"2026-11-01T04:00:00Z","tokens":{"total":6}}"#;
    let path = fixture(
        dir.path(),
        "private-file-name.jsonl",
        &format!("{msg}\n{{bad\n"),
    );
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    let chunk = [b'x'; 4096];
    for _ in 0..=4096 {
        file.write_all(&chunk).unwrap();
    }
    writeln!(file, "\n{msg}").unwrap();
    let legacy = fixture(dir.path(), "too-big.json", "{}");
    fs::OpenOptions::new()
        .write(true)
        .open(legacy)
        .unwrap()
        .set_len(64 * 1024 * 1024 + 1)
        .unwrap();
    let report = collect(&roots, UsageRange::default(), &Utc).unwrap();
    let gemini = &report.sources[2];
    assert_eq!(gemini.status, SourceStatus::Partial);
    assert_eq!(gemini.skipped_files, 1);
    assert_eq!(gemini.skipped_records, 2);
    assert_eq!(gemini.summary.tokens.total, Some(12));
    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains("private-file-name"));
    assert!(!json.contains("too-big"));
    assert!(!json.contains(dir.path().to_str().unwrap()));
}

#[cfg(unix)]
#[test]
fn linked_paths_are_skipped() {
    let (dir, roots) = temp();
    let outside = dir.path().join("outside");
    let secret = fixture(
        &outside,
        "unrelated.jsonl",
        r#"{"type":"gemini","timestamp":"2026-11-01T04:00:00Z","tokens":{"total":200}}"#,
    );
    let path = fixture(
        dir.path(),
        "good.jsonl",
        r#"{"type":"gemini","timestamp":"2026-11-01T04:00:00Z","tokens":{"total":6}}"#,
    );
    std::os::unix::fs::symlink(&secret, path.with_file_name("linked.jsonl")).unwrap();
    std::os::unix::fs::symlink(secret.parent().unwrap(), path.with_file_name("linked-dir"))
        .unwrap();
    let report = collect(&roots, UsageRange::default(), &Utc).unwrap();
    assert_eq!(report.sources[2].status, SourceStatus::Partial);
    assert_eq!(report.sources[2].summary.tokens.total, Some(6));
    assert_eq!(report.sources[2].skipped_files, 2);
}

#[test]
fn report_filters_by_recorded_time_and_local_day() {
    let (dir, roots) = temp();
    fixture(
        dir.path(),
        "session.jsonl",
        r#"{"sessionId":"boundaries","startTime":"2028-01-01T00:00:00Z"}
{"type":"gemini","timestamp":"2026-11-01T03:59:59.998Z","tokens":{"total":100}}
{"type":"gemini","timestamp":"2026-11-01T03:59:59.999Z","tokens":{"total":1}}
{"type":"gemini","timestamp":"2026-11-01T04:00:00Z","tokens":{"total":2}}
{"type":"gemini","timestamp":"2026-11-02T04:59:59.999Z","tokens":{"total":3}}
{"type":"gemini","timestamp":"2026-11-02T05:00:00Z","tokens":{"total":100}}
{"type":"gemini","tokens":{"total":100}}"#,
    );
    let range = UsageRange {
        start_ts_ms: Some(stamp("2026-11-01T03:59:59.999Z")),
        end_ts_ms: Some(stamp("2026-11-02T04:59:59.999Z")),
    };
    let report = collect(&roots, range, &chrono_tz::America::New_York).unwrap();
    let gemini = &report.sources[2];
    assert_eq!(gemini.summary.tokens.total, Some(6));
    assert_eq!(gemini.skipped_records, 1);
    assert_eq!(
        gemini
            .daily
            .iter()
            .map(|d| (d.date.as_str(), d.summary.tokens.total))
            .collect::<Vec<_>>(),
        vec![("2026-10-31", Some(1)), ("2026-11-01", Some(5))]
    );
    assert!(collect(
        &roots,
        UsageRange {
            start_ts_ms: range.end_ts_ms,
            end_ts_ms: range.start_ts_ms
        },
        &Utc
    )
    .is_err());
    assert!(collect(
        &roots,
        UsageRange {
            start_ts_ms: Some(i64::MAX),
            end_ts_ms: None
        },
        &Utc
    )
    .is_err());
}
