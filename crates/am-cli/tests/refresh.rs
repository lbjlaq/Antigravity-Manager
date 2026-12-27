// Unix only: on Windows `dirs::home_dir()` ignores HOME and USERPROFILE, so the test would open the
// real account store.
#![cfg(unix)]

use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Active,
    Disabled,
    Banned,
    Corrupt,
}

struct Outcome {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs `am refresh` with its own account store and a proxy that drops every connection.
fn refresh(accounts: &[(&str, State)], args: &[&str]) -> Outcome {
    let home = tempfile::tempdir().unwrap();
    write_store(home.path(), accounts);
    let empty_path = tempfile::tempdir().unwrap();

    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    std::thread::spawn(move || proxy.incoming().for_each(drop));

    let mut am = Command::new(env!("CARGO_BIN_EXE_am"));
    for name in ["NO_PROXY", "HTTP_PROXY", "ALL_PROXY"] {
        am.env_remove(name).env_remove(name.to_lowercase());
    }
    let out = am
        .arg("refresh")
        .args(args)
        .env("HOME", home.path())
        // Hides `scutil` on macOS: a system proxy would take precedence over HTTPS_PROXY.
        .env("PATH", empty_path.path())
        .env("HTTPS_PROXY", &proxy_url)
        .env("https_proxy", &proxy_url)
        // anyhow would append a backtrace to stderr.
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .output()
        .expect("run am CLI");
    Outcome {
        code: out.status.code(),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    }
}

fn write_store(home: &Path, accounts: &[(&str, State)]) {
    let store = home.join(".antigravity_tools");
    fs::create_dir_all(store.join("accounts")).unwrap();
    let mut index = Vec::new();
    for (id, state) in accounts {
        let email = format!("{id}@example.test");
        let account = serde_json::json!({
            "id": id,
            "email": email,
            "disabled": *state == State::Disabled,
            "banned": *state == State::Banned,
            "token": { "access_token": "", "refresh_token": "fixture" },
        });
        let content = match state {
            State::Corrupt => "{".to_string(),
            _ => account.to_string(),
        };
        fs::write(store.join("accounts").join(format!("{id}.json")), content).unwrap();
        // The index has no `banned` field.
        index.push(serde_json::json!({
            "id": id,
            "email": email,
            "disabled": *state == State::Disabled,
        }));
    }
    let index = serde_json::json!({ "version": "2.0", "accounts": index });
    fs::write(store.join("accounts.json"), index.to_string()).unwrap();
}

#[test]
fn single_refresh_reports_the_cause_once_and_fails() {
    let out = refresh(&[("active", State::Active)], &["active@example.test"]);
    assert_eq!(out.code, Some(1));
    assert!(
        out.stderr
            .contains("Failed to refresh active@example.test: OAuth refresh failed"),
        "{}",
        out.stderr
    );
    assert!(!out.stdout.contains("ailed"), "{}", out.stdout);
}

#[test]
fn full_sync_fails_only_for_enabled_accounts() {
    let out = refresh(
        &[
            ("active", State::Active),
            ("corrupt", State::Corrupt),
            ("disabled", State::Disabled),
            ("banned", State::Banned),
        ],
        &[],
    );
    assert_eq!(out.code, Some(1));
    assert!(out.stdout.contains("4 failed"), "{}", out.stdout);
    assert_eq!(
        out.stderr.trim(),
        "Error: Not refreshed: active@example.test, corrupt@example.test"
    );
}

#[test]
fn known_disabled_accounts_do_not_fail_a_full_sync() {
    let known = [("disabled", State::Disabled), ("banned", State::Banned)];
    for accounts in [&known[..], &[][..]] {
        let out = refresh(accounts, &[]);
        assert_eq!(out.code, Some(0), "{}", out.stderr);
        assert_eq!(out.stderr, "");
    }
}
