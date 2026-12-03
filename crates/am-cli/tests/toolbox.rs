use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn fixture_dir() -> PathBuf {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = workspace
        .join("target")
        .join(format!("toolbox-test-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("create toolbox test fixture");
    dir
}

fn run_am(args: &[&str], cwd: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_am"))
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run am CLI")
}

#[test]
fn toolbox_backup_restore_and_confirmation_are_guarded() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let fixture = fixture_dir();
    let source = fixture.join("sample.txt");
    fs::write(&source, b"original").expect("write source fixture");
    let source_arg = source.to_string_lossy().into_owned();

    let inspected = run_am(&["toolbox", "inspect", &source_arg], &workspace);
    assert!(inspected.status.success());

    let wrong_confirmation = run_am(
        &["toolbox", "backup", &source_arg, "--confirm", "wrong"],
        &workspace,
    );
    assert!(!wrong_confirmation.status.success());
    assert_eq!(fs::read(&source).unwrap(), b"original");

    let outside_destination =
        std::env::temp_dir().join(format!("am-toolbox-backup-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&outside_destination).expect("create outside backup directory");
    let outside_destination_arg = outside_destination.to_string_lossy().into_owned();
    let outside_backup = run_am(
        &[
            "toolbox",
            "backup",
            &source_arg,
            "--confirm",
            &source_arg,
            "--destination",
            &outside_destination_arg,
        ],
        &workspace,
    );
    assert!(!outside_backup.status.success());
    fs::remove_dir_all(outside_destination).expect("remove outside backup directory");

    let backup_result = run_am(
        &["toolbox", "backup", &source_arg, "--confirm", &source_arg],
        &workspace,
    );
    assert!(backup_result.status.success());
    let backup = fs::read_dir(&fixture)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "bak"))
        .expect("timestamped backup created");
    assert_eq!(fs::read(&source).unwrap(), b"original");

    fs::write(&source, b"changed").expect("change target fixture");
    let backup_arg = backup.to_string_lossy().into_owned();
    let restored = run_am(
        &[
            "toolbox",
            "restore",
            &backup_arg,
            &source_arg,
            "--confirm",
            &source_arg,
        ],
        &workspace,
    );
    assert!(restored.status.success());
    assert_eq!(fs::read(&source).unwrap(), b"original");

    fs::remove_dir_all(fixture).expect("remove toolbox test fixture");
}

#[test]
fn toolbox_rejects_paths_outside_workspace_and_directories() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let outside = std::env::temp_dir().join(format!("am-toolbox-{}.txt", uuid::Uuid::new_v4()));
    fs::write(&outside, b"outside").expect("write outside fixture");
    let outside_arg = outside.to_string_lossy().into_owned();
    let result = run_am(&["toolbox", "inspect", &outside_arg], &workspace);
    assert!(!result.status.success());
    fs::remove_file(outside).expect("remove outside fixture");

    let directory = workspace.join("crates");
    let directory_arg = directory.to_string_lossy().into_owned();
    let result = run_am(&["toolbox", "inspect", &directory_arg], &workspace);
    assert!(!result.status.success());
}
