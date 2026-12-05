use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

fn run(home: &Path, gemini_home: &Path, tz: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_am"))
        .args(args)
        .current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("APPDATA", home.join("appdata"))
        .env("LOCALAPPDATA", home.join("localappdata"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("GEMINI_CLI_HOME", gemini_home)
        .env("TZ", tz)
        .output()
        .unwrap()
}

fn fixture(home: &Path, content: &str) -> std::path::PathBuf {
    let chats = home.join(".gemini/tmp/project/chats");
    fs::create_dir_all(&chats).unwrap();
    let file = chats.join("session.jsonl");
    fs::write(&file, content).unwrap();
    file
}

fn report(output: std::process::Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn local_stats_command_reads_only_fixture() {
    let home = tempfile::tempdir().unwrap();
    let override_home = home.path().join("gemini");
    let message = r#"{"type":"gemini","timestamp":"2026-11-01T04:00:00Z","model":"synthetic","tokens":{"total":7}}"#;
    let file = fixture(&override_home, message);
    let result = report(run(
        home.path(),
        &override_home,
        "UTC",
        &[
            "stats",
            "--source",
            "local",
            "--date",
            "2026-11-01",
            "--json",
        ],
    ));
    let sources = result["sources"].as_array().unwrap();
    assert_eq!(
        sources
            .iter()
            .map(|s| s["source"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["antigravity", "agy", "gemini_cli"]
    );
    assert_eq!(
        sources[2]["summary"],
        json!({
            "recorded_turns": 1, "sessions": 1,
            "tokens": {"prompt": null, "uncached_prompt": null, "output": null, "cached": null, "thoughts": null, "tool_prompt": null, "total": 7}
        })
    );
    let account = run(
        home.path(),
        &override_home,
        "UTC",
        &["stats", "--source", "local", "--view", "account", "--json"],
    );
    assert!(!account.status.success());
    assert!(String::from_utf8_lossy(&account.stderr).contains("account"));
    assert!(account.stdout.is_empty());
    assert_eq!(fs::read(file).unwrap(), message.as_bytes());
    assert!(!home.path().join(".antigravity_tools").exists());
}

// Windows chrono::Local uses the OS timezone rather than the TZ variable.
#[cfg(unix)]
#[test]
fn local_stats_calendar_date_includes_dst_day() {
    let home = tempfile::tempdir().unwrap();
    for (date, before, first, last, after) in [
        (
            "2026-11-01",
            "2026-11-01T03:59:59.999Z",
            "2026-11-01T04:00:00Z",
            "2026-11-02T04:59:59.999Z",
            "2026-11-02T05:00:00Z",
        ),
        (
            "2026-03-08",
            "2026-03-08T04:59:59.999Z",
            "2026-03-08T05:00:00Z",
            "2026-03-09T03:59:59.999Z",
            "2026-03-09T04:00:00Z",
        ),
    ] {
        let messages = [(before, 100), (first, 3), (last, 4), (after, 100)].map(|(time, total)| {
            json!({"type": "gemini", "timestamp": time, "tokens": {"total": total}}).to_string()
        });
        fixture(home.path(), &messages.join("\n"));
        let result = report(run(
            home.path(),
            home.path(),
            "America/New_York",
            &["stats", "--source", "local", "--date", date, "--json"],
        ));
        let source = &result["sources"][2];
        assert_eq!(source["summary"]["tokens"]["total"], 7);
        assert_eq!(source["daily"].as_array().unwrap().len(), 1);
        assert_eq!(source["daily"][0]["date"], date);
    }
}
