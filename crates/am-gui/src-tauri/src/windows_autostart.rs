use std::env::current_exe;
use windows_registry::{CURRENT_USER, LOCAL_MACHINE};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const FLAG: &str = "--minimized";

// auto-launch 0.6 concatenates app_path and arguments verbatim in the Run value.
pub fn enable(app: &tauri::AppHandle) -> Result<(), String> {
    let exe = current_exe().map_err(|e| e.to_string())?;
    auto_launch::AutoLaunch::new(
        &app.package_info().name,
        &format!("\"{}\"", exe.display()),
        auto_launch::WindowsEnableMode::Dynamic,
        &[FLAG],
    )
    .enable()
    .map_err(|e| e.to_string())
}

pub fn registered(app: &tauri::AppHandle) -> Result<bool, String> {
    let exe = current_exe().map_err(|e| e.to_string())?;
    let expected = format!("\"{}\" {FLAG}", exe.display());
    let legacy = format!("{} {FLAG}", exe.display());
    for hive in [CURRENT_USER, LOCAL_MACHINE] {
        if check_registration(hive, RUN, &app.package_info().name, &legacy, &expected)? {
            return Ok(true);
        }
    }
    Ok(false)
}

// Older versions registered the same executable without quoting its path.
// Repair only an exact legacy command; keep the Windows StartupApproved state.
fn check_registration(
    hive: &windows_registry::Key,
    subkey: &str,
    name: &str,
    legacy: &str,
    expected: &str,
) -> Result<bool, String> {
    match hive.open(subkey).and_then(|key| key.get_string(name)) {
        Ok(value) if value.eq_ignore_ascii_case(expected) => Ok(true),
        Ok(value) if value.eq_ignore_ascii_case(legacy) => {
            hive.options()
                .write()
                .open(subkey)
                .and_then(|key| key.set_string(name, expected))
                .map_err(|e| e.to_string())?;
            Ok(true)
        }
        Ok(_) => Ok(false),
        // windows-registry returns HRESULT_FROM_WIN32, not a raw OS error.
        Err(err) if matches!(err.code().0 as u32, 0x80070002 | 0x80070003) => Ok(false),
        Err(err) => Err(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_only_matching_legacy_command() {
        let fixture = format!(r"Software\AM-Test-{}", uuid::Uuid::new_v4());
        let key = CURRENT_USER.create(&fixture).unwrap();
        let legacy = r"C:\测试 安装\am-gui.exe --minimized";
        let quoted = r#""C:\测试 安装\am-gui.exe" --minimized"#;
        let check =
            || check_registration(CURRENT_USER, &fixture, "fixture", legacy, quoted).unwrap();
        assert!(!check());
        key.set_string("fixture", "another.exe --minimized")
            .unwrap();
        assert!(!check());
        assert_eq!(
            key.get_string("fixture").unwrap(),
            "another.exe --minimized"
        );
        key.set_string("fixture", legacy).unwrap();
        assert!(check());
        assert_eq!(key.get_string("fixture").unwrap(), quoted);
        assert!(check());
        drop(key);
        CURRENT_USER.remove_tree(&fixture).unwrap();
    }
}
