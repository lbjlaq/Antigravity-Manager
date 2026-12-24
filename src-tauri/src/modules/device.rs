use crate::models::DeviceProfile;
use crate::modules::{account, logger, process};
use chrono::Local;
use rand::Rng;
use rusqlite::Connection;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const GLOBAL_BASELINE: &str = "device_original.json";

fn get_data_dir() -> Result<PathBuf, String> {
    account::get_data_dir()
}

const CLASSIC_STORAGE_FOLDERS: &[&str] = &["Antigravity", "antigravity"];
const IDE_STORAGE_FOLDERS: &[&str] = &[
    "Antigravity IDE",
    "antigravity-ide",
    "AntigravityIDE",
    "antigravity_ide",
];

fn storage_json_subpath(app_root: &Path) -> PathBuf {
    app_root
        .join("User")
        .join("globalStorage")
        .join("storage.json")
}

fn find_process_or_portable_storage(target_ide: Option<&str>) -> Option<PathBuf> {
    let (user_data_dir, exe_path) = process::get_user_data_dir_and_executable_path(target_ide);

    // 1) --user-data-dir flag
    if let Some(user_data_dir) = user_data_dir {
        let path = storage_json_subpath(&user_data_dir);
        if path.exists() {
            return Some(path);
        }
    }

    // 2) Portable mode (based on executable data/user-data)
    if let Some(exe_path) = exe_path {
        if let Some(parent) = exe_path.parent() {
            let portable = storage_json_subpath(&parent.join("data").join("user-data"));
            if portable.exists() {
                return Some(portable);
            }
        }
    }

    None
}

fn resolve_storage_path_in_base_dirs(
    base_dirs: &[PathBuf],
    primary_folders: &[&str],
    fallback_folders: &[&str],
) -> Result<PathBuf, String> {
    // Pass 1: prefer a folder that already has storage.json on disk.
    for folders in [primary_folders, fallback_folders] {
        for base in base_dirs {
            for folder_name in folders {
                let path = storage_json_subpath(&base.join(folder_name));
                if path.exists() {
                    return Ok(path);
                }
            }
        }
    }

    // Pass 2: fresh install whose root folder exists but storage.json is not created yet.
    for folders in [primary_folders, fallback_folders] {
        for base in base_dirs {
            for folder_name in folders {
                let app_dir = base.join(folder_name);
                if app_dir.exists() {
                    return Ok(storage_json_subpath(&app_dir));
                }
            }
        }
    }

    Err("storage_json_not_found".to_string())
}

/// Find storage.json path (prefer custom/portable paths)
pub fn get_storage_path(target_ide: Option<&str>) -> Result<PathBuf, String> {
    if let Some(path) = find_process_or_portable_storage(target_ide) {
        return Ok(path);
    }
    if target_ide.is_none() {
        if let Some(path) = find_process_or_portable_storage(Some("ide")) {
            return Ok(path);
        }
    }

    let (primary_folders, fallback_folders): (&[&str], &[&str]) = match target_ide {
        Some("ide") => (IDE_STORAGE_FOLDERS, &[]),
        // Explicit classic/code/cursor targets stay strictly isolated from Antigravity IDE.
        Some(_) => (CLASSIC_STORAGE_FOLDERS, &[]),
        None => (CLASSIC_STORAGE_FOLDERS, IDE_STORAGE_FOLDERS),
    };

    let mut base_dirs: Vec<PathBuf> = Vec::new();

    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().ok_or("failed_to_get_home_dir")?;
        base_dirs.push(home.join("Library").join("Application Support"));
    }

    #[cfg(target_os = "windows")]
    {
        let appdata =
            std::env::var("APPDATA").map_err(|_| "failed_to_get_appdata_env".to_string())?;
        base_dirs.push(PathBuf::from(appdata));
    }

    #[cfg(target_os = "linux")]
    {
        let home = dirs::home_dir().ok_or("failed_to_get_home_dir")?;
        base_dirs.push(home.join(".config"));
    }

    resolve_storage_path_in_base_dirs(&base_dirs, primary_folders, fallback_folders)
}

/// Get directory of storage.json
pub fn get_storage_dir() -> Result<PathBuf, String> {
    let path = get_storage_path(None)?;
    let dir = path
        .parent()
        .map(|p| p.to_path_buf())
        .ok_or_else(|| "failed_to_get_storage_parent_dir".to_string())?;
    if !dir.exists() {
        fs::create_dir_all(&dir).map_err(|e| format!("failed_to_create_storage_dir: {}", e))?;
    }
    Ok(dir)
}

/// Get state.vscdb path (same directory as storage.json)
#[allow(dead_code)]
pub fn get_state_db_path() -> Result<PathBuf, String> {
    let dir = get_storage_dir()?;
    Ok(dir.join("state.vscdb"))
}

/// Backup storage.json, returns backup file path
#[allow(dead_code)]
pub fn backup_storage(storage_path: &Path) -> Result<PathBuf, String> {
    if !storage_path.exists() {
        return Err(format!("storage_json_missing: {:?}", storage_path));
    }
    let dir = storage_path
        .parent()
        .ok_or_else(|| "failed_to_get_storage_parent_dir".to_string())?;
    let backup_path = dir.join(format!(
        "storage.json.backup_{}",
        Local::now().format("%Y%m%d_%H%M%S")
    ));
    fs::copy(storage_path, &backup_path).map_err(|e| format!("backup_failed: {}", e))?;
    Ok(backup_path)
}

/// Read current device profile from storage.json
#[allow(dead_code)]
pub fn read_profile(storage_path: &Path) -> Result<DeviceProfile, String> {
    let content = fs::read_to_string(storage_path)
        .map_err(|e| format!("read_failed ({:?}): {}", storage_path, e))?;
    let json: Value = serde_json::from_str(&content)
        .map_err(|e| format!("parse_failed ({:?}): {}", storage_path, e))?;

    // Supports nested telemetry or flat telemetry.xxx
    let get_field = |key: &str| -> Option<String> {
        if let Some(obj) = json.get("telemetry").and_then(|v| v.as_object()) {
            if let Some(v) = obj.get(key).and_then(|v| v.as_str()) {
                return Some(v.to_string());
            }
        }
        if let Some(v) = json
            .get(format!("telemetry.{key}"))
            .and_then(|v| v.as_str())
        {
            return Some(v.to_string());
        }
        None
    };

    Ok(DeviceProfile {
        machine_id: get_field("machineId").ok_or("missing_machine_id")?,
        mac_machine_id: get_field("macMachineId").ok_or("missing_mac_machine_id")?,
        dev_device_id: get_field("devDeviceId").ok_or("missing_dev_device_id")?,
        sqm_id: get_field("sqmId").ok_or("missing_sqm_id")?,
    })
}

/// Write device profile to storage.json
pub fn write_profile(storage_path: &Path, profile: &DeviceProfile) -> Result<(), String> {
    let mut json: Value = if storage_path.exists() {
        let content =
            fs::read_to_string(storage_path).map_err(|e| format!("read_failed: {}", e))?;
        serde_json::from_str(&content).map_err(|e| format!("parse_failed: {}", e))?
    } else {
        if let Some(parent) = storage_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        serde_json::json!({})
    };

    // Ensure telemetry is an object
    if !json.get("telemetry").map_or(false, |v| v.is_object()) {
        if json.as_object_mut().is_some() {
            json["telemetry"] = serde_json::json!({});
        } else {
            return Err("json_top_level_not_object".to_string());
        }
    }

    if let Some(telemetry) = json.get_mut("telemetry").and_then(|v| v.as_object_mut()) {
        telemetry.insert(
            "machineId".to_string(),
            Value::String(profile.machine_id.clone()),
        );
        telemetry.insert(
            "macMachineId".to_string(),
            Value::String(profile.mac_machine_id.clone()),
        );
        telemetry.insert(
            "devDeviceId".to_string(),
            Value::String(profile.dev_device_id.clone()),
        );
        telemetry.insert("sqmId".to_string(), Value::String(profile.sqm_id.clone()));
    } else {
        return Err("telemetry_not_object".to_string());
    }

    // Write flat keys as well, compatible with old formats
    if let Some(map) = json.as_object_mut() {
        map.insert(
            "telemetry.machineId".to_string(),
            Value::String(profile.machine_id.clone()),
        );
        map.insert(
            "telemetry.macMachineId".to_string(),
            Value::String(profile.mac_machine_id.clone()),
        );
        map.insert(
            "telemetry.devDeviceId".to_string(),
            Value::String(profile.dev_device_id.clone()),
        );
        map.insert(
            "telemetry.sqmId".to_string(),
            Value::String(profile.sqm_id.clone()),
        );
    }

    // Sync storage.serviceMachineId (match with devDeviceId), place at root level
    if let Some(map) = json.as_object_mut() {
        map.insert(
            "storage.serviceMachineId".to_string(),
            Value::String(profile.dev_device_id.clone()),
        );
    }

    let updated =
        serde_json::to_string_pretty(&json).map_err(|e| format!("serialize_failed: {}", e))?;
    fs::write(storage_path, updated)
        .map_err(|e| format!("write_failed ({:?}): {}", storage_path, e))?;
    logger::log_info(&format!("device_profile_written to {:?}", storage_path));

    // Sync ItemTable.storage.serviceMachineId and telemetry.serviceMachineId in state.vscdb
    let _ = sync_state_service_machine_id_value(storage_path, &profile.dev_device_id);
    // Sync app-root machineid / .updaterId files when present alongside User/globalStorage/storage.json
    sync_app_root_machine_files(storage_path, profile);
    Ok(())
}

/// Only sync serviceMachineId, don't change other fields
#[allow(dead_code)]
pub fn sync_service_machine_id(storage_path: &Path, service_id: &str) -> Result<(), String> {
    let content = fs::read_to_string(storage_path).map_err(|e| format!("read_failed: {}", e))?;
    let mut json: Value =
        serde_json::from_str(&content).map_err(|e| format!("parse_failed: {}", e))?;

    if let Some(map) = json.as_object_mut() {
        map.insert(
            "storage.serviceMachineId".to_string(),
            Value::String(service_id.to_string()),
        );
    }

    let updated =
        serde_json::to_string_pretty(&json).map_err(|e| format!("serialize_failed: {}", e))?;
    fs::write(storage_path, updated).map_err(|e| format!("write_failed: {}", e))?;
    logger::log_info("service_machine_id_synced");

    let _ = sync_state_service_machine_id_value(storage_path, service_id);
    Ok(())
}

/// Read serviceMachineId from storage.json (fallback to devDeviceId), sync back if missing and sync state.vscdb
#[allow(dead_code)]
pub fn sync_service_machine_id_from_storage(storage_path: &Path) -> Result<(), String> {
    if !storage_path.exists() {
        return Err("storage_json_missing".to_string());
    }
    let content = fs::read_to_string(storage_path).map_err(|e| format!("read_failed: {}", e))?;
    let mut json: Value =
        serde_json::from_str(&content).map_err(|e| format!("parse_failed: {}", e))?;

    let service_id = json
        .get("storage.serviceMachineId")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| {
            json.get("telemetry")
                .and_then(|t| t.get("devDeviceId"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .or_else(|| {
            json.get("telemetry.devDeviceId")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .ok_or("missing_ids_in_storage")?;

    let mut dirty = false;
    if json
        .get("storage.serviceMachineId")
        .and_then(|v| v.as_str())
        .is_none()
    {
        if let Some(map) = json.as_object_mut() {
            map.insert(
                "storage.serviceMachineId".to_string(),
                Value::String(service_id.clone()),
            );
            dirty = true;
        }
    }

    if dirty {
        let updated =
            serde_json::to_string_pretty(&json).map_err(|e| format!("serialize_failed: {}", e))?;
        fs::write(storage_path, updated).map_err(|e| format!("write_failed: {}", e))?;
        logger::log_info("service_machine_id_added");
    }

    sync_state_service_machine_id_value(storage_path, &service_id)
}

/// state.vscdb 与目标客户端的 storage.json 同目录；必须从调用方的 storage_path 推导，
/// 不能走默认经典版路径，否则切换 IDE 账号时会把指纹写进经典版数据库
fn state_db_path_for(storage_path: &Path) -> Result<PathBuf, String> {
    storage_path
        .parent()
        .map(|dir| dir.join("state.vscdb"))
        .ok_or_else(|| "failed_to_get_storage_parent_dir".to_string())
}

/// Resolve `<app_root>` from `<app_root>/User/globalStorage/storage.json`.
fn app_root_for_storage_path(storage_path: &Path) -> Option<PathBuf> {
    let global_storage = storage_path.parent()?;
    if global_storage.file_name().and_then(|n| n.to_str()) != Some("globalStorage") {
        return None;
    }
    let user_dir = global_storage.parent()?;
    if user_dir.file_name().and_then(|n| n.to_str()) != Some("User") {
        return None;
    }
    user_dir.parent().map(Path::to_path_buf)
}

/// Deterministically derive a stable per-profile lowercase UUID for Electron's `.updaterId`
/// so each account keeps a consistent updater identifier distinct from both other accounts
/// and its own `machineid` file.
pub fn derive_updater_id(profile: &DeviceProfile) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"antigravity-updater-id:");
    hasher.update(profile.dev_device_id.as_bytes());
    hasher.update(b":");
    hasher.update(profile.mac_machine_id.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).to_string()
}

fn sync_app_root_machine_files(storage_path: &Path, profile: &DeviceProfile) {
    let Some(app_root) = app_root_for_storage_path(storage_path) else {
        return;
    };

    let machineid_path = app_root.join("machineid");
    if machineid_path.is_file() {
        if let Err(e) = fs::write(&machineid_path, &profile.dev_device_id) {
            logger::log_warn(&format!(
                "Failed to sync app-root machineid ({:?}): {}",
                machineid_path, e
            ));
        }
    }

    let updater_id_path = app_root.join(".updaterId");
    if updater_id_path.is_file() {
        let updater_id = derive_updater_id(profile);
        if let Err(e) = fs::write(&updater_id_path, &updater_id) {
            logger::log_warn(&format!(
                "Failed to sync app-root .updaterId ({:?}): {}",
                updater_id_path, e
            ));
        }
    }
}

fn sync_state_service_machine_id_value(
    storage_path: &Path,
    service_id: &str,
) -> Result<(), String> {
    let db_path = state_db_path_for(storage_path)?;
    if !db_path.exists() {
        logger::log_warn(&format!("state_db_missing: {:?}", db_path));
        return Ok(());
    }

    let conn = Connection::open(&db_path).map_err(|e| format!("db_open_failed: {}", e))?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(2000));
    conn.execute(
        "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT PRIMARY KEY, value TEXT);",
        [],
    )
    .map_err(|e| format!("failed_to_create_item_table: {}", e))?;
    conn.execute(
        "INSERT OR REPLACE INTO ItemTable (key, value) VALUES ('storage.serviceMachineId', ?1);",
        [service_id],
    )
    .map_err(|e| format!("failed_to_write_to_db: {}", e))?;
    conn.execute(
        "INSERT OR REPLACE INTO ItemTable (key, value) VALUES ('telemetry.serviceMachineId', ?1);",
        [service_id],
    )
    .map_err(|e| format!("failed_to_write_telemetry_service_id: {}", e))?;
    logger::log_info("service_machine_id_synced_to_db");
    Ok(())
}

/// Load/Save global original profile (shared across all accounts)
pub fn load_global_original() -> Option<DeviceProfile> {
    if let Ok(dir) = get_data_dir() {
        let path = dir.join(GLOBAL_BASELINE);
        if path.exists() {
            if let Ok(content) = fs::read_to_string(&path) {
                if let Ok(profile) = serde_json::from_str::<DeviceProfile>(&content) {
                    return Some(profile);
                }
            }
        }
    }
    None
}

pub fn save_global_original(profile: &DeviceProfile) -> Result<(), String> {
    let dir = get_data_dir()?;
    let path = dir.join(GLOBAL_BASELINE);
    if path.exists() {
        return Ok(()); // already exists, don't overwrite
    }
    let content =
        serde_json::to_string_pretty(profile).map_err(|e| format!("serialize_failed: {}", e))?;
    fs::write(&path, content).map_err(|e| format!("write_failed: {}", e))
}

/// List storage.json backups in current directory (descending by time)
#[allow(dead_code)]
pub fn list_backups(storage_path: &Path) -> Result<Vec<PathBuf>, String> {
    let dir = storage_path
        .parent()
        .ok_or_else(|| "failed_to_get_storage_parent_dir".to_string())?;
    let mut backups = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.starts_with("storage.json.backup_") {
                    backups.push(path);
                }
            }
        }
    }
    // Sort by modification time (new to old)
    backups.sort_by(|a, b| {
        let ma = fs::metadata(a).and_then(|m| m.modified()).ok();
        let mb = fs::metadata(b).and_then(|m| m.modified()).ok();
        mb.cmp(&ma)
    });
    Ok(backups)
}

/// Restore backup to storage.json. If use_oldest=true, use oldest backup, else use latest.
#[allow(dead_code)]
pub fn restore_backup(storage_path: &Path, use_oldest: bool) -> Result<PathBuf, String> {
    let backups = list_backups(storage_path)?;
    if backups.is_empty() {
        return Err("no_backups_found".to_string());
    }
    let target = if use_oldest {
        backups.last().unwrap().clone()
    } else {
        backups.first().unwrap().clone()
    };
    // backup current first
    let _ = backup_storage(storage_path)?;
    fs::copy(&target, storage_path).map_err(|e| format!("restore_failed: {}", e))?;
    logger::log_info(&format!("storage_json_restored: {:?}", target));
    Ok(target)
}

/// Generate a new set of VS Code / Antigravity native device fingerprints.
///
/// Matches native VS Code / Electron telemetry formats:
/// - `machine_id`: 64-char lowercase hex (SHA-256 format, no legacy Cursor `auth0|user_` prefix)
/// - `mac_machine_id`: lowercase UUID v4
/// - `dev_device_id`: lowercase UUID v4
/// - `sqm_id`: braced uppercase UUID
pub fn generate_profile() -> DeviceProfile {
    DeviceProfile {
        machine_id: random_hex(64),
        mac_machine_id: new_standard_machine_id(),
        dev_device_id: Uuid::new_v4().to_string(),
        sqm_id: format!("{{{}}}", Uuid::new_v4().to_string().to_uppercase()),
    }
}

fn random_hex(length: usize) -> String {
    const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut rng = rand::thread_rng();
    (0..length)
        .map(|_| HEX_DIGITS[rng.gen_range(0..16)] as char)
        .collect()
}

fn new_standard_machine_id() -> String {
    // xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx (y in 8..b)
    let mut rng = rand::thread_rng();
    let mut id = String::with_capacity(36);
    for ch in "xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx".chars() {
        if ch == '-' || ch == '4' {
            id.push(ch);
        } else if ch == 'x' {
            id.push_str(&format!("{:x}", rng.gen_range(0..16)));
        } else if ch == 'y' {
            id.push_str(&format!("{:x}", rng.gen_range(8..12)));
        }
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_profile_syncs_state_db_next_to_target_storage() {
        let tmp = tempfile::tempdir().unwrap();
        let storage_path = tmp.path().join("storage.json");
        fs::write(&storage_path, "{}").unwrap();
        let db_path = tmp.path().join("state.vscdb");
        Connection::open(&db_path).unwrap();

        let profile = DeviceProfile {
            machine_id: "machine".to_string(),
            mac_machine_id: "mac".to_string(),
            dev_device_id: "dev-device-under-test".to_string(),
            sqm_id: "sqm".to_string(),
        };
        write_profile(&storage_path, &profile).unwrap();

        let stored: String = Connection::open(&db_path)
            .unwrap()
            .query_row(
                "SELECT value FROM ItemTable WHERE key = 'storage.serviceMachineId'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, "dev-device-under-test");

        let telemetry_stored: String = Connection::open(&db_path)
            .unwrap()
            .query_row(
                "SELECT value FROM ItemTable WHERE key = 'telemetry.serviceMachineId'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(telemetry_stored, "dev-device-under-test");
    }

    #[test]
    fn generate_profile_uses_native_hex64_machine_id_and_valid_uuids() {
        let p1 = generate_profile();
        let p2 = generate_profile();

        assert_eq!(p1.machine_id.len(), 64);
        assert!(
            p1.machine_id
                .chars()
                .all(|c| matches!(c, '0'..='9' | 'a'..='f')),
            "machine_id must be 64-char lowercase hex without Cursor prefix: {}",
            p1.machine_id
        );
        assert!(!p1.machine_id.starts_with("auth0|"));
        assert!(Uuid::parse_str(&p1.mac_machine_id).is_ok());
        assert!(Uuid::parse_str(&p1.dev_device_id).is_ok());
        assert!(p1.sqm_id.starts_with('{') && p1.sqm_id.ends_with('}'));
        assert!(Uuid::parse_str(&p1.sqm_id[1..p1.sqm_id.len() - 1]).is_ok());
        assert_ne!(p1.machine_id, p2.machine_id);
        assert_ne!(p1.dev_device_id, p2.dev_device_id);
    }

    #[test]
    fn write_profile_syncs_existing_app_root_machineid_and_updater_id() {
        let tmp = tempfile::tempdir().unwrap();
        let app_root = tmp.path().join("Antigravity");
        let storage_path = storage_json_subpath(&app_root);
        fs::create_dir_all(storage_path.parent().unwrap()).unwrap();
        fs::write(&storage_path, "{}").unwrap();
        fs::write(app_root.join("machineid"), "stale-machine-id").unwrap();
        fs::write(app_root.join(".updaterId"), "stale-updater-id").unwrap();

        let profile_a = generate_profile();
        let profile_b = generate_profile();

        write_profile(&storage_path, &profile_a).unwrap();
        let mid_a = fs::read_to_string(app_root.join("machineid")).unwrap();
        let upd_a = fs::read_to_string(app_root.join(".updaterId")).unwrap();
        assert_eq!(mid_a, profile_a.dev_device_id);
        assert_eq!(upd_a, derive_updater_id(&profile_a));
        assert_ne!(mid_a, upd_a);
        assert!(Uuid::parse_str(&upd_a).is_ok());

        write_profile(&storage_path, &profile_b).unwrap();
        let mid_b = fs::read_to_string(app_root.join("machineid")).unwrap();
        let upd_b = fs::read_to_string(app_root.join(".updaterId")).unwrap();
        assert_eq!(mid_b, profile_b.dev_device_id);
        assert_ne!(upd_a, upd_b);

        // Switching back to profile_a restores the exact same .updaterId
        write_profile(&storage_path, &profile_a).unwrap();
        assert_eq!(
            fs::read_to_string(app_root.join(".updaterId")).unwrap(),
            upd_a
        );
    }

    #[test]
    fn write_profile_auto_creates_missing_storage_json() {
        let tmp = tempfile::tempdir().unwrap();
        let storage_path = tmp
            .path()
            .join("nested")
            .join("globalStorage")
            .join("storage.json");
        assert!(!storage_path.exists());

        let profile = DeviceProfile {
            machine_id: "machine-auto".to_string(),
            mac_machine_id: "mac-auto".to_string(),
            dev_device_id: "dev-auto".to_string(),
            sqm_id: "sqm-auto".to_string(),
        };
        // 自动创建父目录与 storage.json，不再因缺少文件而报错 (Fixes #3270)
        write_profile(&storage_path, &profile)
            .expect("write_profile must succeed even if storage.json was missing");
        assert!(storage_path.exists());

        let read_back =
            read_profile(&storage_path).expect("read_profile must read auto-created profile");
        assert_eq!(read_back.machine_id, "machine-auto");
        assert_eq!(read_back.dev_device_id, "dev-auto");
    }

    #[test]
    fn onboarding_preserves_invalid_files_and_updates_other_candidates() {
        let tmp = tempfile::tempdir().unwrap();
        let broken = tmp.path().join("truncated.json");
        let array = tmp.path().join("array.json");
        let valid = tmp.path().join("valid.json");
        let truncated = r#"{"preferences":{"theme":"dark""#;
        std::fs::write(&broken, truncated).unwrap();
        std::fs::write(&array, "[1,2]").unwrap();
        std::fs::write(&valid, r#"{"preferences":{"theme":"dark"}}"#).unwrap();

        super::sync_onboarding_files(
            vec![broken.clone(), array.clone(), valid.clone()],
            "test@example.com",
            true,
        );

        assert_eq!(std::fs::read_to_string(broken).unwrap(), truncated);
        assert_eq!(std::fs::read_to_string(array).unwrap(), "[1,2]");
        let updated: serde_json::Value =
            serde_json::from_slice(&std::fs::read(valid).unwrap()).unwrap();
        assert_eq!(updated["preferences"]["theme"], "dark");
        assert_eq!(updated["jetski.onboarding.lastLoginIsGcpTos"], "true");
    }

    #[test]
    fn test_sync_classic_app_storage_onboarding() {
        let tmp = tempfile::tempdir().unwrap();
        let app_storage = tmp.path().join("app_storage.json");
        std::fs::write(&app_storage, r#"{"existing_key": "val"}"#).unwrap();

        let email = "test_onboarding@example.com";
        super::sync_onboarding_files(vec![app_storage.clone()], email, false);

        let read_back: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&std::fs::read_to_string(&app_storage).unwrap()).unwrap();
        assert_eq!(
            read_back
                .get("agy.onboarding.lastLoginUsername")
                .and_then(|v| v.as_str()),
            Some(email)
        );
        assert_eq!(
            read_back
                .get("agy.onboarding.lastLoginIsGcpTos")
                .and_then(|v| v.as_str()),
            Some("false")
        );
        assert_eq!(
            read_back.get("existing_key").and_then(|v| v.as_str()),
            Some("val")
        );
    }

    #[test]
    fn test_resolve_storage_path_prefers_existing_ide_file_over_empty_classic_dir_when_target_none()
    {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("Antigravity")).unwrap();
        let ide_storage = storage_json_subpath(&root.join("Antigravity IDE"));
        fs::create_dir_all(ide_storage.parent().unwrap()).unwrap();
        fs::write(&ide_storage, "{}").unwrap();

        let resolved = resolve_storage_path_in_base_dirs(
            &[root.to_path_buf()],
            CLASSIC_STORAGE_FOLDERS,
            IDE_STORAGE_FOLDERS,
        )
        .unwrap();
        assert_eq!(resolved, ide_storage);
    }

    #[test]
    fn test_resolve_storage_path_finds_ide_only_install_when_target_none() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ide_storage = storage_json_subpath(&root.join("antigravity-ide"));
        fs::create_dir_all(ide_storage.parent().unwrap()).unwrap();
        fs::write(&ide_storage, "{}").unwrap();

        let resolved = resolve_storage_path_in_base_dirs(
            &[root.to_path_buf()],
            CLASSIC_STORAGE_FOLDERS,
            IDE_STORAGE_FOLDERS,
        )
        .unwrap();
        assert_eq!(resolved, ide_storage);
    }

    #[test]
    fn test_resolve_storage_path_preserves_strict_isolation_for_explicit_classic_and_ide_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ide_storage = storage_json_subpath(&root.join("Antigravity IDE"));
        fs::create_dir_all(ide_storage.parent().unwrap()).unwrap();
        fs::write(&ide_storage, "{}").unwrap();

        let classic_err =
            resolve_storage_path_in_base_dirs(&[root.to_path_buf()], CLASSIC_STORAGE_FOLDERS, &[]);
        assert_eq!(classic_err.unwrap_err(), "storage_json_not_found");

        let ide_ok =
            resolve_storage_path_in_base_dirs(&[root.to_path_buf()], IDE_STORAGE_FOLDERS, &[])
                .unwrap();
        assert_eq!(ide_ok, ide_storage);
    }

    #[test]
    fn test_resolve_storage_path_falls_back_to_existing_app_root_for_fresh_install() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("Antigravity IDE")).unwrap();

        let resolved = resolve_storage_path_in_base_dirs(
            &[root.to_path_buf()],
            CLASSIC_STORAGE_FOLDERS,
            IDE_STORAGE_FOLDERS,
        )
        .unwrap();
        assert_eq!(
            resolved,
            storage_json_subpath(&root.join("Antigravity IDE"))
        );
    }
}

/// 获取 Electron 经典版全局持久化配置 (app_storage.json) 的候选路径
pub fn get_app_storage_candidate_paths(target_ide: Option<&str>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let (user_data_dir, exe_path) = process::get_user_data_dir_and_executable_path(target_ide);

    // 1) --user-data-dir flag
    if let Some(user_data_dir) = user_data_dir {
        paths.push(user_data_dir.join("app_storage.json"));
    }

    // 2) Portable mode (based on executable data/user-data)
    if let Some(exe_path) = exe_path {
        if let Some(parent) = exe_path.parent() {
            paths.push(
                parent
                    .join("data")
                    .join("user-data")
                    .join("app_storage.json"),
            );
        }
    }

    let folder_names: &[&str] = if target_ide == Some("ide") {
        &["Antigravity IDE", "antigravity-ide", "AntigravityIDE"]
    } else {
        &["Antigravity", "antigravity"]
    };

    #[cfg(target_os = "macos")]
    if let Some(home) = dirs::home_dir() {
        for folder_name in folder_names {
            paths.push(home.join(format!(
                "Library/Application Support/{}/app_storage.json",
                folder_name
            )));
        }
    }

    #[cfg(target_os = "windows")]
    if let Some(app_data) = dirs::data_dir() {
        for folder_name in folder_names {
            paths.push(app_data.join(format!("{}/app_storage.json", folder_name)));
        }
    }

    #[cfg(target_os = "linux")]
    if let Some(config_dir) = dirs::config_dir() {
        for folder_name in folder_names {
            paths.push(config_dir.join(format!("{}/app_storage.json", folder_name)));
        }
    }

    paths
}

/// 同步 Electron 经典版专属全局持久化配置 (app_storage.json) 中的用户协议与条款状态，
/// 消除切号后弹出“One last thing before getting started... / Terms of Service”二次确认卡片 (Fixes #4026)
pub fn sync_classic_app_storage_onboarding(
    target_ide: Option<&str>,
    email: &str,
    is_gcp_tos: bool,
) {
    sync_onboarding_files(
        get_app_storage_candidate_paths(target_ide),
        email,
        is_gcp_tos,
    );
}

fn sync_onboarding_files(candidate_paths: Vec<PathBuf>, email: &str, is_gcp_tos: bool) {
    let tos_str = if is_gcp_tos { "true" } else { "false" };

    for path in candidate_paths {
        if !path.exists() {
            continue;
        }

        let mut data: serde_json::Map<String, serde_json::Value> = match std::fs::read_to_string(
            &path,
        ) {
            // A partially written or unfamiliar host file must never be replaced
            // with just our onboarding fields (#4283).
            Ok(content) => match serde_json::from_str(&content) {
                Ok(data) => data,
                Err(_) => {
                    crate::modules::logger::log_warn(
                            "[Desktop] Skipped onboarding sync: expected a JSON object; existing file preserved.",
                        );
                    continue;
                }
            },
            Err(_) => {
                crate::modules::logger::log_warn(
                    "[Desktop] Could not read onboarding state; skipping file.",
                );
                continue;
            }
        };

        data.insert(
            "agy.onboarding.lastLoginUsername".to_string(),
            serde_json::json!(email),
        );
        data.insert(
            "agy.onboarding.lastLoginIsGcpTos".to_string(),
            serde_json::json!(tos_str),
        );
        data.insert(
            "jetski.onboarding.lastLoginUsername".to_string(),
            serde_json::json!(email),
        );
        data.insert(
            "jetski.onboarding.lastLoginIsGcpTos".to_string(),
            serde_json::json!(tos_str),
        );
        data.insert(
            "ide-install-wizard-shown".to_string(),
            serde_json::json!("true"),
        );

        if let Ok(new_content) = serde_json::to_string_pretty(&data) {
            match std::fs::write(&path, new_content) {
                Ok(()) => {
                    crate::modules::logger::log_info("[Desktop] Synchronized onboarding state.")
                }
                Err(err) => crate::modules::logger::log_warn(&format!(
                    "[Desktop] Failed to write onboarding state: {:?}",
                    err.kind()
                )),
            }
        }
    }
}
