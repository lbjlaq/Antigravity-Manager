use crate::modules::process;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::fs;
use std::path::PathBuf;

/// Antigravity 版本信息
#[derive(Debug, Clone)]
pub struct AntigravityVersion {
    pub short_version: String,
    #[allow(dead_code)] // 预留给构建/诊断输出
    pub bundle_version: String,
}

/// 从任意字符串中提取第一个语义化版本号 (X.Y.Z)
#[allow(dead_code)]
fn extract_semver(raw: &str) -> Option<String> {
    for token in raw.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let t = token.trim_matches(|c: char| c == '"' || c == '\'' || c == '(' || c == ')');
        if t.is_empty() {
            continue;
        }
        let mut parts = t.split('.');
        let p1 = parts.next();
        let p2 = parts.next();
        let p3 = parts.next();
        if p1.is_some()
            && p2.is_some()
            && p3.is_some()
            && [p1.unwrap(), p2.unwrap(), p3.unwrap()]
                .iter()
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        {
            return Some(t.to_string());
        }
    }
    None
}

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

static VERSION_CACHE: LazyLock<Mutex<HashMap<String, (AntigravityVersion, Instant)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const CACHE_TTL: Duration = Duration::from_secs(60);

#[allow(dead_code)]
pub fn clear_version_cache() {
    if let Ok(mut guard) = VERSION_CACHE.lock() {
        guard.clear();
    }
}

/// 检测 Antigravity 版本（跨平台，支持预快照路径优先与内存缓存）
pub fn get_antigravity_version_with_path(
    target_ide: Option<&str>,
    preferred_path: Option<&std::path::Path>,
) -> Result<AntigravityVersion, String> {
    let cache_key = format!(
        "{}:{}",
        target_ide.unwrap_or("default"),
        preferred_path
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default()
    );

    if let Ok(guard) = VERSION_CACHE.lock() {
        if let Some((ver, timestamp)) = guard.get(&cache_key) {
            if timestamp.elapsed() < CACHE_TTL {
                return Ok(ver.clone());
            }
        }
    }

    // 1. 优先使用预捕获路径，若无则探查 Antigravity 可执行文件路径
    let exe_path = preferred_path
        .map(|p| p.to_path_buf())
        .or_else(|| process::get_antigravity_executable_path(target_ide))
        .ok_or("Unable to locate Antigravity executable")?;

    // 2. 根据平台读取版本信息
    let res: Result<AntigravityVersion, String> = {
        #[cfg(target_os = "macos")]
        {
            get_version_macos(&exe_path)
        }

        #[cfg(target_os = "windows")]
        {
            get_version_windows(&exe_path)
        }

        #[cfg(target_os = "linux")]
        {
            get_version_linux(&exe_path)
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            Err("Unsupported operating system".to_string())
        }
    };

    if let Ok(ref ver) = res {
        if let Ok(mut guard) = VERSION_CACHE.lock() {
            guard.insert(cache_key, (ver.clone(), Instant::now()));
        }
    }

    res
}

/// 检测 Antigravity 版本（跨平台）
pub fn get_antigravity_version(target_ide: Option<&str>) -> Result<AntigravityVersion, String> {
    get_antigravity_version_with_path(target_ide, None)
}

/// macOS: 从 Info.plist 读取版本
#[cfg(target_os = "macos")]
fn get_version_macos(exe_path: &PathBuf) -> Result<AntigravityVersion, String> {
    use plist::Value;

    // exe_path 可能是 /Applications/Antigravity.app 或内部可执行文件
    // 需要找到 .app 目录
    let path_str = exe_path.to_string_lossy();
    let app_path = if let Some(idx) = path_str.find(".app") {
        PathBuf::from(&path_str[..idx + 4])
    } else {
        exe_path.clone()
    };

    let info_plist_path = app_path.join("Contents/Info.plist");
    if !info_plist_path.exists() {
        return Err(format!("Info.plist not found: {:?}", info_plist_path));
    }

    let content =
        fs::read(&info_plist_path).map_err(|e| format!("Failed to read Info.plist: {}", e))?;

    let plist: Value =
        plist::from_bytes(&content).map_err(|e| format!("Failed to parse Info.plist: {}", e))?;

    let dict = plist
        .as_dictionary()
        .ok_or("Info.plist is not a dictionary")?;

    let short_version = dict
        .get("CFBundleShortVersionString")
        .and_then(|v| v.as_string())
        .ok_or("CFBundleShortVersionString not found")?;

    let bundle_version = dict
        .get("CFBundleVersion")
        .and_then(|v| v.as_string())
        .unwrap_or(short_version);

    Ok(AntigravityVersion {
        short_version: short_version.to_string(),
        bundle_version: bundle_version.to_string(),
    })
}

/// Windows: 从可执行文件元数据读取版本（纯原生 Win32 API，不调用 powershell）
#[cfg(target_os = "windows")]
fn get_version_windows(exe_path: &PathBuf) -> Result<AntigravityVersion, String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "version")]
    extern "system" {
        fn GetFileVersionInfoSizeW(lptstrFilename: *const u16, lpdwHandle: *mut u32) -> u32;
        fn GetFileVersionInfoW(
            lptstrFilename: *const u16,
            dwHandle: u32,
            dwLen: u32,
            lpData: *mut std::ffi::c_void,
        ) -> i32;
        fn VerQueryValueW(
            pBlock: *const std::ffi::c_void,
            lpSubBlock: *const u16,
            lplpBuffer: *mut *mut std::ffi::c_void,
            puLen: *mut u32,
        ) -> i32;
    }

    let mut path_u16: Vec<u16> = exe_path.as_os_str().encode_wide().collect();
    path_u16.push(0);

    let mut dummy: u32 = 0;
    let size = unsafe { GetFileVersionInfoSizeW(path_u16.as_ptr(), &mut dummy) };
    if size == 0 {
        return Err("Failed to get version info size from executable".to_string());
    }

    let mut data = vec![0u8; size as usize];
    let ok =
        unsafe { GetFileVersionInfoW(path_u16.as_ptr(), 0, size, data.as_mut_ptr() as *mut _) };
    if ok == 0 {
        return Err("Failed to read version info from executable".to_string());
    }

    let subblock_root: Vec<u16> = OsStr::new(r"\").encode_wide().chain(Some(0)).collect();
    let mut root_buf: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut root_len: u32 = 0;

    #[repr(C)]
    struct VsFixedFileInfo {
        dw_signature: u32,
        dw_struc_version: u32,
        dw_file_version_ms: u32,
        dw_file_version_ls: u32,
        dw_product_version_ms: u32,
        dw_product_version_ls: u32,
        dw_file_flags_mask: u32,
        dw_file_flags: u32,
        dw_file_os: u32,
        dw_file_type: u32,
        dw_file_subtype: u32,
        dw_file_date_ms: u32,
        dw_file_date_ls: u32,
    }

    if unsafe {
        VerQueryValueW(
            data.as_ptr() as *const _,
            subblock_root.as_ptr(),
            &mut root_buf,
            &mut root_len,
        )
    } != 0
        && !root_buf.is_null()
        && (root_len as usize) >= std::mem::size_of::<VsFixedFileInfo>()
    {
        let ffi = unsafe { &*(root_buf as *const VsFixedFileInfo) };
        let major = (ffi.dw_file_version_ms >> 16) & 0xffff;
        let minor = ffi.dw_file_version_ms & 0xffff;
        let patch = (ffi.dw_file_version_ls >> 16) & 0xffff;
        let build = ffi.dw_file_version_ls & 0xffff;
        let version = if build > 0 {
            format!("{}.{}.{}.{}", major, minor, patch, build)
        } else {
            format!("{}.{}.{}", major, minor, patch)
        };
        return Ok(AntigravityVersion {
            short_version: version.clone(),
            bundle_version: version,
        });
    }

    Err("Version information not found in executable".to_string())
}

/// 从 asar / json 头部字节缓冲区中提取 version 语义化版本号（跨平台安全函数）
#[allow(dead_code)]
fn extract_version_from_asar_bytes(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    if let Some(pos) = text.find("\"version\"") {
        let remainder = &text[pos..];
        if let Some(colon) = remainder.find(':') {
            let val_part = &remainder[colon + 1..];
            if let Some(start) = val_part.find('"') {
                let rest = &val_part[start + 1..];
                if let Some(end) = rest.find('"') {
                    let ver = &rest[..end];
                    if let Some(semver) = extract_semver(ver) {
                        return Some(semver);
                    }
                }
            }
        }
    }
    None
}

#[allow(dead_code)]
const MAX_ASAR_HEADER_BYTES: usize = 16 * 1024 * 1024;
#[allow(dead_code)]
const MAX_ASAR_ENTRY_BYTES: usize = 1024 * 1024;

#[allow(dead_code)]
fn extract_version_from_json_bytes(bytes: &[u8]) -> Option<AntigravityVersion> {
    let json: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let version = json.get("version")?.as_str()?;
    let semver = extract_semver(version)?;
    Some(AntigravityVersion {
        short_version: semver,
        bundle_version: version.to_string(),
    })
}

#[allow(dead_code)]
fn parse_asar_offset(entry: &serde_json::Value) -> Option<u64> {
    let val = entry.get("offset")?;
    if let Some(s) = val.as_str() {
        return s.parse::<u64>().ok();
    }
    val.as_u64()
}

/// 按 Electron ASAR (Chromium Pickle) 格式精准读取根目录 package.json / product.json 中的版本，
/// 避免仅读取前 64KB 遗漏大索引 ASAR，或误匹配 node_modules 内第三方依赖的 version 字段。
#[allow(dead_code)]
fn extract_version_from_asar_reader<R: std::io::Read + std::io::Seek>(
    reader: &mut R,
) -> Option<AntigravityVersion> {
    use std::io::SeekFrom;

    let mut preamble = [0u8; 16];
    reader.read_exact(&mut preamble).ok()?;

    let size_pickle_len = u32::from_le_bytes(preamble[0..4].try_into().ok()?);
    let header_size = u32::from_le_bytes(preamble[4..8].try_into().ok()?);
    let header_payload_size = u32::from_le_bytes(preamble[8..12].try_into().ok()?);
    let json_len = u32::from_le_bytes(preamble[12..16].try_into().ok()?);

    if size_pickle_len != 4 || header_size < 8 || header_payload_size < 4 {
        return None;
    }
    if header_payload_size > header_size - 4 {
        return None;
    }
    if json_len == 0 || json_len > header_payload_size - 4 {
        return None;
    }

    let json_len_usize = usize::try_from(json_len).ok()?;
    if json_len_usize > MAX_ASAR_HEADER_BYTES {
        return None;
    }

    let data_start = 8u64.checked_add(u64::from(header_size))?;

    let mut header_buf = vec![0u8; json_len_usize];
    reader.read_exact(&mut header_buf).ok()?;

    let header_json: serde_json::Value = serde_json::from_slice(&header_buf).ok()?;
    let files = header_json.get("files")?.as_object()?;

    for filename in ["package.json", "product.json"] {
        let Some(entry) = files.get(filename) else {
            continue;
        };
        if entry.get("unpacked").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        let Some(size) = entry.get("size").and_then(|v| v.as_u64()) else {
            continue;
        };
        if size == 0 || size > MAX_ASAR_ENTRY_BYTES as u64 {
            continue;
        }
        let Some(offset) = parse_asar_offset(entry) else {
            continue;
        };
        let Some(entry_pos) = data_start.checked_add(offset) else {
            continue;
        };
        let Ok(size_usize) = usize::try_from(size) else {
            continue;
        };

        if reader.seek(SeekFrom::Start(entry_pos)).is_err() {
            continue;
        }
        let mut entry_buf = vec![0u8; size_usize];
        if reader.read_exact(&mut entry_buf).is_err() {
            continue;
        }
        if let Some(version) = extract_version_from_json_bytes(&entry_buf) {
            return Some(version);
        }
    }

    None
}

#[allow(dead_code)]
fn read_version_from_install_dir(root: &std::path::Path) -> Option<AntigravityVersion> {
    let candidate_jsons = [
        root.join("resources/app/package.json"),
        root.join("resources/app/product.json"),
        root.join("package.json"),
        root.join("product.json"),
    ];

    for json_path in candidate_jsons {
        if let Ok(bytes) = std::fs::read(json_path) {
            if let Some(version) = extract_version_from_json_bytes(&bytes) {
                return Some(version);
            }
        }
    }

    let asar_path = root.join("resources/app.asar");
    let Ok(mut file) = std::fs::File::open(asar_path) else {
        return None;
    };
    extract_version_from_asar_reader(&mut file)
}

/// Linux: 从 package.json、product.json 或 asar 静态元数据中读取版本，严禁直接执行 GUI 二进制文件
#[cfg(target_os = "linux")]
fn get_version_linux(exe_path: &PathBuf) -> Result<AntigravityVersion, String> {
    // 1. 尝试解析符号链接获取真实可执行文件路径
    let real_exe = fs::canonicalize(exe_path).unwrap_or_else(|_| exe_path.clone());

    // 2. 按优先级构建候选安装根目录（先查可执行文件所在目录，再兜底常见标准路径）
    let mut candidate_roots = Vec::new();
    if let Some(parent) = real_exe.parent() {
        candidate_roots.push(parent.to_path_buf());
    }
    if let Some(parent) = exe_path.parent() {
        let parent_buf = parent.to_path_buf();
        if !candidate_roots.contains(&parent_buf) {
            candidate_roots.push(parent_buf);
        }
    }

    // 常见 Linux 预设安装路径（deb / rpm / AppImage 解包 / 自定义目录）
    let standard_roots = [
        "/opt/Antigravity",
        "/opt/antigravity",
        "/opt/Antigravity IDE",
        "/opt/antigravity-ide",
        "/usr/share/antigravity",
        "/usr/lib/antigravity",
    ];
    for root in standard_roots {
        let root_path = PathBuf::from(root);
        if !candidate_roots.contains(&root_path) {
            candidate_roots.push(root_path);
        }
    }

    // 3. 逐目录检查明文 package.json / product.json 与 resources/app.asar，
    //    防止其他标准目录中的旧版 IDE 覆盖当前运行客户端的 app.asar
    for root in &candidate_roots {
        if let Some(version) = read_version_from_install_dir(root) {
            return Ok(version);
        }
    }

    // [FIX #3728] 严禁在此处调用 Command::new(exe_path).arg("--version")！
    // Electron/桌面 GUI 应用在 Linux 下不支持 --version 退出参数，再次执行会触发 single-instance IPC
    // 导致运行中的窗口每隔数秒就被强制置于最前台夺取焦点；未运行时则会被意外静默拉起。
    Err("Unable to statically determine Antigravity version on Linux".to_string())
}

/// 判断是否为新版本 (>= 1.16.5)
pub fn is_new_version(version: &AntigravityVersion) -> bool {
    compare_version(&version.short_version, "1.16.5") >= std::cmp::Ordering::Equal
}

/// 比较版本号
pub fn compare_version(v1: &str, v2: &str) -> std::cmp::Ordering {
    let parts1: Vec<u32> = v1.split('.').filter_map(|s| s.parse().ok()).collect();
    let parts2: Vec<u32> = v2.split('.').filter_map(|s| s.parse().ok()).collect();

    for i in 0..parts1.len().max(parts2.len()) {
        let p1 = parts1.get(i).unwrap_or(&0);
        let p2 = parts2.get(i).unwrap_or(&0);
        match p1.cmp(p2) {
            std::cmp::Ordering::Equal => continue,
            other => return other,
        }
    }
    std::cmp::Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_comparison() {
        assert_eq!(
            compare_version("1.16.5", "1.16.4"),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            compare_version("1.16.5", "1.16.5"),
            std::cmp::Ordering::Equal
        );
        assert_eq!(
            compare_version("1.16.4", "1.16.5"),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            compare_version("1.17.0", "1.16.5"),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            compare_version("2.0.0", "1.16.5"),
            std::cmp::Ordering::Greater
        );
    }

    #[test]
    fn test_is_new_version() {
        let old = AntigravityVersion {
            short_version: "1.16.4".to_string(),
            bundle_version: "1.16.4".to_string(),
        };
        assert!(!is_new_version(&old));

        let new = AntigravityVersion {
            short_version: "1.16.5".to_string(),
            bundle_version: "1.16.5".to_string(),
        };
        assert!(is_new_version(&new));

        let newer = AntigravityVersion {
            short_version: "1.17.0".to_string(),
            bundle_version: "1.17.0".to_string(),
        };
        assert!(is_new_version(&newer));
    }

    #[test]
    fn test_extract_semver_from_messy_output() {
        let raw = "1.107.0\n1504c8cc4b34dbfbb4a97ebe954b3da2b5634516\nx64";
        assert_eq!(extract_semver(raw), Some("1.107.0".to_string()));
    }

    #[test]
    fn test_extract_version_from_asar_bytes() {
        let asar_header = br#"{"files":{"package.json":{"size":214,"offset":"0"},"index.js":{}},"version":"2.3.4"}"#;
        assert_eq!(
            extract_version_from_asar_bytes(asar_header),
            Some("2.3.4".to_string())
        );

        let asar_nested = br#"{"files":{"app":{"files":{"package.json":{"version":"3.0.1"}}}},"name":"antigravity"}"#;
        assert_eq!(
            extract_version_from_asar_bytes(asar_nested),
            Some("3.0.1".to_string())
        );

        let invalid = b"random header with no version string";
        assert_eq!(extract_version_from_asar_bytes(invalid), None);
    }

    fn build_test_asar(entries: &[(&str, &[u8])], extra_dummy_files: usize) -> Vec<u8> {
        let mut files_map = serde_json::Map::new();
        let mut payload = Vec::new();

        for i in 0..extra_dummy_files {
            let mut dummy = serde_json::Map::new();
            dummy.insert("size".to_string(), serde_json::json!(0));
            dummy.insert("offset".to_string(), serde_json::json!("0"));
            let key = format!("dummy_entry_{i:05}_padding_to_exceed_64k.js");
            files_map.insert(key, serde_json::Value::Object(dummy));
        }

        for (name, content) in entries {
            let offset = payload.len();
            payload.extend_from_slice(content);
            let mut meta = serde_json::Map::new();
            meta.insert("size".to_string(), serde_json::json!(content.len()));
            meta.insert("offset".to_string(), serde_json::json!(offset.to_string()));
            files_map.insert((*name).to_string(), serde_json::Value::Object(meta));
        }

        let mut root = serde_json::Map::new();
        root.insert("files".to_string(), serde_json::Value::Object(files_map));
        let header_json = serde_json::to_vec(&serde_json::Value::Object(root)).unwrap();
        let json_len = header_json.len() as u32;
        let pad_len = (4 - (header_json.len() % 4)) % 4;
        let header_payload_size = 4 + json_len + pad_len as u32;
        let header_size = 4 + header_payload_size;

        let mut out = Vec::new();
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(&header_size.to_le_bytes());
        out.extend_from_slice(&header_payload_size.to_le_bytes());
        out.extend_from_slice(&json_len.to_le_bytes());
        out.extend_from_slice(&header_json);
        out.resize(out.len() + pad_len, 0);
        out.extend_from_slice(&payload);
        out
    }

    #[test]
    fn test_extract_version_from_large_asar_ignores_dependency_versions() {
        let dep_pkg = br#"{"name":"@bufbuild/protobuf","version":"2.11.0"}"#;
        let root_pkg = br#"{"name":"antigravity","version":"2.39.0"}"#;
        let asar = build_test_asar(&[("dep.json", dep_pkg), ("package.json", root_pkg)], 1200);
        assert!(asar.len() > 65536);

        let mut cursor = std::io::Cursor::new(asar);
        let ver = extract_version_from_asar_reader(&mut cursor).unwrap();
        assert_eq!(ver.short_version, "2.39.0");
        assert_eq!(ver.bundle_version, "2.39.0");
    }

    #[test]
    fn test_extract_version_from_asar_falls_back_to_product_json() {
        let root_pkg: &[u8] = br#"{"name":"antigravity"}"#;
        let product_json: &[u8] = br#"{"version":"2.39.0"}"#;
        let entries = [("package.json", root_pkg), ("product.json", product_json)];
        let asar = build_test_asar(&entries, 0);

        let mut cursor = std::io::Cursor::new(asar);
        let ver = extract_version_from_asar_reader(&mut cursor).unwrap();
        assert_eq!(ver.short_version, "2.39.0");
    }

    #[test]
    fn test_extract_version_from_asar_rejects_malformed_inputs() {
        let mut empty = std::io::Cursor::new(Vec::<u8>::new());
        assert!(extract_version_from_asar_reader(&mut empty).is_none());

        let bad_bytes = vec![8, 0, 0, 0, 16, 0, 0, 0, 12, 0, 0, 0, 2, 0, 0, 0];
        let mut bad_pickle = std::io::Cursor::new(bad_bytes);
        assert!(extract_version_from_asar_reader(&mut bad_pickle).is_none());

        let mut truncated = build_test_asar(&[("package.json", br#"{"version":"2.39.0"}"#)], 0);
        truncated.truncate(truncated.len() - 5);
        let mut cursor = std::io::Cursor::new(truncated);
        assert!(extract_version_from_asar_reader(&mut cursor).is_none());
    }

    #[test]
    fn test_read_version_from_install_dir_prefers_plain_json_then_asar() {
        let dir = tempfile::tempdir().unwrap();
        let resources_dir = dir.path().join("resources");
        std::fs::create_dir_all(&resources_dir).unwrap();

        let asar = build_test_asar(&[("package.json", br#"{"version":"2.39.0"}"#)], 1200);
        std::fs::write(resources_dir.join("app.asar"), asar).unwrap();

        let from_asar = read_version_from_install_dir(dir.path()).unwrap();
        assert_eq!(from_asar.short_version, "2.39.0");

        let unpacked_app = resources_dir.join("app");
        std::fs::create_dir_all(&unpacked_app).unwrap();
        let pkg_path = unpacked_app.join("package.json");
        std::fs::write(pkg_path, r#"{"version":"2.40.0"}"#).unwrap();

        let from_plain = read_version_from_install_dir(dir.path()).unwrap();
        assert_eq!(from_plain.short_version, "2.40.0");
    }

    #[test]
    fn test_version_caching() {
        clear_version_cache();
        let cache_key = "test_target:test_path";
        let ver = AntigravityVersion {
            short_version: "2.5.0".to_string(),
            bundle_version: "2.5.0".to_string(),
        };

        {
            let mut guard = VERSION_CACHE.lock().unwrap();
            guard.insert(cache_key.to_string(), (ver.clone(), Instant::now()));
        }

        {
            let guard = VERSION_CACHE.lock().unwrap();
            let cached = guard.get(cache_key);
            assert!(cached.is_some());
            assert_eq!(cached.unwrap().0.short_version, "2.5.0");
        }

        clear_version_cache();
        {
            let guard = VERSION_CACHE.lock().unwrap();
            assert!(guard.get(cache_key).is_none());
        }
    }
}
