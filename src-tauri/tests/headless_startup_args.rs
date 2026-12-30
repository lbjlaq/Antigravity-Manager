use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn missing_bind_values_fail_before_initializing_the_gateway() {
    for (args, flag) in [
        (&["--host"][..], "--host"),
        (&["--host", " "][..], "--host"),
        (&["-h", "--no-web"][..], "-h"),
        (&["--port"][..], "--port"),
        (&["-p", "--no-web"][..], "-p"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let mut child = Command::new(env!("CARGO_BIN_EXE_antigravity-server"))
            .args(args)
            .env("ABV_DATA_DIR", &data)
            .env("ABV_HOST", "127.0.0.1")
            .env("ABV_PORT", "0")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                child.wait().unwrap();
                panic!("{args:?} started the gateway instead of rejecting a missing value");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}: {stderr}");
        assert!(
            stderr.contains(&format!("Missing value for {flag}")),
            "{args:?}: {stderr}"
        );
        assert!(!data.exists(), "{args:?} initialized the data directory");
    }
}
