use crate::modules::logger;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

const GITHUB_API_URL: &str =
    "https://api.github.com/repos/lbjlaq/Antigravity-Manager/releases/latest";
const GITHUB_RELEASES_API_URL: &str =
    "https://api.github.com/repos/lbjlaq/Antigravity-Manager/releases?per_page=15";
const GITHUB_RAW_URL: &str =
    "https://raw.githubusercontent.com/lbjlaq/Antigravity-Manager/main/package.json";
const JSDELIVR_URL: &str =
    "https://cdn.jsdelivr.net/gh/lbjlaq/Antigravity-Manager@main/package.json";
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_CHECK_INTERVAL_HOURS: u64 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    Stable,
    Beta,
}

impl Default for UpdateChannel {
    fn default() -> Self {
        if CURRENT_VERSION.contains('-') {
            UpdateChannel::Beta
        } else {
            UpdateChannel::Stable
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub download_url: String, // previously release_url
    pub release_notes: String,
    pub published_at: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default)]
    pub channel: Option<UpdateChannel>,
    #[serde(default)]
    pub updater_json_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateSettings {
    pub auto_check: bool,
    pub last_check_time: u64,
    #[serde(default = "default_check_interval")]
    pub check_interval_hours: u64,
    #[serde(default)]
    pub update_channel: UpdateChannel,
}

fn default_check_interval() -> u64 {
    DEFAULT_CHECK_INTERVAL_HOURS
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            auto_check: true,
            last_check_time: 0,
            check_interval_hours: DEFAULT_CHECK_INTERVAL_HOURS,
            update_channel: UpdateChannel::default(),
        }
    }
}

/// 更新设置的局部补丁：仅覆盖显式提供的字段，未提供的字段保留磁盘上的现有值。
///
/// 该结构同时服务于 Web (Axum) 与桌面 (Tauri) 两条链路：
/// - Web 前端 `invoke('save_update_settings', { settings: { ... } })` 经 HTTP 原样透传；
/// - 桌面端由 Tauri 按参数名 `settings` 自动解包。
///
/// 直接用完整结构体落盘会带来两个历史问题：前端硬编码的 `last_check_time: 0`
/// 会清空最近检查时间并触发立即检查；部分调用点省略的 `update_channel` 会因
/// `#[serde(default)]` 被静默重置为构建默认通道。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateSettingsPatch {
    pub auto_check: Option<bool>,
    pub last_check_time: Option<u64>,
    pub check_interval_hours: Option<u64>,
    pub update_channel: Option<UpdateChannel>,
}

impl UpdateSettingsPatch {
    /// 补丁未携带任何字段时视为无效请求，避免静默返回成功。
    pub fn is_empty(&self) -> bool {
        self.auto_check.is_none()
            && self.last_check_time.is_none()
            && self.check_interval_hours.is_none()
            && self.update_channel.is_none()
    }
}

impl UpdateSettings {
    /// 将补丁字段合并进当前设置，未提供的字段保持不变。
    pub fn apply_patch(&mut self, patch: UpdateSettingsPatch) {
        if let Some(auto_check) = patch.auto_check {
            self.auto_check = auto_check;
        }
        if let Some(last_check_time) = patch.last_check_time {
            self.last_check_time = last_check_time;
        }
        if let Some(check_interval_hours) = patch.check_interval_hours {
            self.check_interval_hours = check_interval_hours;
        }
        if let Some(update_channel) = patch.update_channel {
            self.update_channel = update_channel;
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    body: Option<String>,
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubReleaseAsset {
    name: String,
    browser_download_url: String,
}

pub const STABLE_UPDATER_JSON_URL: &str =
    "https://github.com/lbjlaq/Antigravity-Manager/releases/latest/download/updater.json";
pub const PREVIEW_UPDATER_JSON_URL: &str =
    "https://github.com/lbjlaq/Antigravity-Manager/releases/download/preview/updater.json";

pub fn get_upstream_proxy_url() -> Option<String> {
    if let Ok(config) = crate::modules::config::load_app_config() {
        if config.proxy.upstream_proxy.enabled && !config.proxy.upstream_proxy.url.trim().is_empty()
        {
            let url = config.proxy.upstream_proxy.url.trim();
            let normalized = if !url.contains("://") {
                format!("http://{}", url)
            } else {
                url.to_string()
            };
            return Some(normalized);
        }
    }

    // 兜底：若未显式配置上游代理，尝试从系统环境变量获取代理 (HTTPS_PROXY / HTTP_PROXY / ALL_PROXY)
    for env_var in &[
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Ok(val) = std::env::var(env_var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let normalized = if !trimmed.contains("://") {
                    format!("http://{}", trimmed)
                } else {
                    trimmed.to_string()
                };
                return Some(normalized);
            }
        }
    }

    None
}

/// Check for updates with improved strategy:
/// 1. Check updater.json based on selected channel (Stable vs Beta)
/// 2. Fallback to GitHub API (Release or Pre-release)
pub async fn check_for_updates() -> Result<UpdateInfo, String> {
    let settings = load_update_settings().unwrap_or_default();
    check_for_updates_with_channel(settings.update_channel).await
}

/// Check for updates for an explicit channel (allows instant channel switching verification)
pub async fn check_for_updates_with_channel(channel: UpdateChannel) -> Result<UpdateInfo, String> {
    let mut info = check_for_updates_internal(channel).await?;
    info.proxy_url = get_upstream_proxy_url();
    info.channel = Some(channel);
    Ok(info)
}

async fn check_for_updates_internal(channel: UpdateChannel) -> Result<UpdateInfo, String> {
    // 1. Try updater.json first (Critical for functional Auto-Update)
    match check_updater_json_channel(channel).await {
        Ok(info) => return Ok(info),
        Err(e) => {
            logger::log_warn(&format!(
                "{:?} updater.json check failed: {}. Trying fallbacks...",
                channel, e
            ));
        }
    }

    // 2. Try GitHub API
    match check_github_api_channel(channel).await {
        Ok(info) => return Ok(info),
        Err(e) => {
            logger::log_warn(&format!(
                "GitHub API ({:?}) check failed: {}. Trying static fallbacks...",
                channel, e
            ));
        }
    }

    // 3. Try GitHub Raw (only applies to stable/main)
    if channel == UpdateChannel::Stable {
        if let Ok(info) = check_static_url(GITHUB_RAW_URL, "GitHub Raw").await {
            return Ok(info);
        }
        if let Ok(info) = check_static_url(JSDELIVR_URL, "jsDelivr").await {
            return Ok(info);
        }
    }

    Err(format!(
        "Failed to fetch updates for {:?} channel. Please check network/proxy settings.",
        channel
    ))
}

#[derive(Debug, Deserialize)]
struct UpdaterJson {
    version: String,
    notes: Option<String>,
    pub_date: Option<String>,
}

async fn create_client() -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .user_agent("Antigravity-Manager")
        .timeout(std::time::Duration::from_secs(10));

    // Load config to check for upstream proxy
    if let Some(proxy_url) = get_upstream_proxy_url() {
        logger::log_info(&format!(
            "Update checker using upstream proxy: {}",
            proxy_url
        ));
        match reqwest::Proxy::all(&proxy_url) {
            Ok(proxy) => {
                builder = builder.proxy(proxy);
            }
            Err(e) => {
                logger::log_warn(&format!("Failed to parse proxy URL '{}': {}", proxy_url, e));
            }
        }
    }

    builder
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))
}

async fn check_updater_json_channel(channel: UpdateChannel) -> Result<UpdateInfo, String> {
    let client = create_client().await?;
    let target_url = match channel {
        UpdateChannel::Stable => STABLE_UPDATER_JSON_URL,
        UpdateChannel::Beta => PREVIEW_UPDATER_JSON_URL,
    };

    logger::log_info(&format!(
        "Checking for updates via {:?} updater.json ({})...",
        channel, target_url
    ));

    let response = client.get(target_url).send().await;

    let (response, actual_url) = match response {
        Ok(res) if res.status().is_success() => (res, target_url.to_string()),
        other => {
            if channel == UpdateChannel::Beta {
                logger::log_info("Preview updater.json endpoint unavailable, checking latest prerelease assets from GitHub API...");
                if let Ok(asset_url) = fetch_prerelease_updater_json_url(&client).await {
                    let res = client
                        .get(&asset_url)
                        .send()
                        .await
                        .map_err(|e| format!("Request failed: {}", e))?;
                    if !res.status().is_success() {
                        return Err(format!(
                            "fallback prerelease updater.json returned status {}",
                            res.status()
                        ));
                    }
                    (res, asset_url)
                } else {
                    let err_msg = match other {
                        Ok(res) => format!("status {}", res.status()),
                        Err(e) => e.to_string(),
                    };
                    return Err(format!("updater.json returned {}", err_msg));
                }
            } else {
                let err_msg = match other {
                    Ok(res) => format!("status {}", res.status()),
                    Err(e) => e.to_string(),
                };
                return Err(format!("updater.json returned {}", err_msg));
            }
        }
    };

    let updater_info: UpdaterJson = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse updater.json: {}", e))?;

    let latest_version = normalize_version_str(&updater_info.version).to_string();
    let current_version = CURRENT_VERSION.to_string();
    let has_update = compare_versions_for_channel(&latest_version, &current_version, channel);

    if has_update {
        logger::log_info(&format!(
            "New version found ({:?} updater.json): {} (Current: {})",
            channel, latest_version, current_version
        ));
    } else {
        logger::log_info(&format!(
            "Up to date ({:?} updater.json): {} (Matches {})",
            channel, current_version, latest_version
        ));
    }

    let download_url = format!(
        "https://github.com/lbjlaq/Antigravity-Manager/releases/tag/v{}",
        latest_version
    );

    Ok(UpdateInfo {
        current_version,
        latest_version,
        has_update,
        download_url,
        release_notes: updater_info
            .notes
            .unwrap_or_else(|| "Release notes available on GitHub.".to_string()),
        published_at: updater_info
            .pub_date
            .unwrap_or_else(|| Utc::now().to_rfc3339()),
        source: Some(format!("{:?} updater.json", channel)),
        proxy_url: None,
        channel: Some(channel),
        updater_json_url: Some(actual_url),
    })
}

fn find_updater_json_asset_url(release: &GitHubRelease) -> Option<String> {
    release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("updater.json"))
        .map(|a| a.browser_download_url.clone())
}

fn is_selectable_prerelease(release: &GitHubRelease) -> bool {
    if release.draft || !release.prerelease {
        return false;
    }
    let tag = release.tag_name.trim();
    if tag.eq_ignore_ascii_case("preview") {
        return false;
    }
    parse_semver(tag).is_some()
}

fn select_latest_prerelease(releases: Vec<GitHubRelease>) -> Option<GitHubRelease> {
    let mut best: Option<(ParsedSemver, GitHubRelease)> = None;
    for release in releases {
        if !is_selectable_prerelease(&release) {
            continue;
        }
        let Some(parsed) = parse_semver(&release.tag_name) else {
            continue;
        };
        let is_newer = match &best {
            None => true,
            Some((best_ver, _)) => {
                compare_parsed_semver_for_channel(&parsed, best_ver, UpdateChannel::Beta)
            }
        };
        if is_newer {
            best = Some((parsed, release));
        }
    }
    best.map(|(_, release)| release)
}

fn select_prerelease_updater_json_url(releases: &[GitHubRelease]) -> Option<String> {
    let mut best: Option<(ParsedSemver, String)> = None;
    for release in releases {
        if !is_selectable_prerelease(release) {
            continue;
        }
        let Some(asset_url) = find_updater_json_asset_url(release) else {
            continue;
        };
        let Some(parsed) = parse_semver(&release.tag_name) else {
            continue;
        };
        let is_newer = match &best {
            None => true,
            Some((best_ver, _)) => {
                compare_parsed_semver_for_channel(&parsed, best_ver, UpdateChannel::Beta)
            }
        };
        if is_newer {
            best = Some((parsed, asset_url));
        }
    }
    best.map(|(_, url)| url)
}

async fn fetch_prerelease_updater_json_url(client: &reqwest::Client) -> Result<String, String> {
    let response = client
        .get(GITHUB_RELEASES_API_URL)
        .send()
        .await
        .map_err(|e| format!("Failed to query releases: {}", e))?;

    if !response.status().is_success() {
        return Err(format!(
            "Releases API returned status {}",
            response.status()
        ));
    }

    let releases: Vec<GitHubRelease> = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse releases: {}", e))?;

    select_prerelease_updater_json_url(&releases)
        .ok_or_else(|| "No updater.json found in latest pre-releases".to_string())
}

/// Resolve a versioned pre-release `updater.json` asset URL for Beta native updates
/// when the rolling `preview` endpoint is unavailable.
pub async fn resolve_fallback_prerelease_updater_json_url() -> Result<String, String> {
    let client = create_client().await?;
    fetch_prerelease_updater_json_url(&client).await
}

async fn check_github_api_channel(channel: UpdateChannel) -> Result<UpdateInfo, String> {
    let client = create_client().await?;
    logger::log_info(&format!(
        "Checking for updates via GitHub API ({:?} channel)...",
        channel
    ));

    let release = match channel {
        UpdateChannel::Stable => {
            let response = client
                .get(GITHUB_API_URL)
                .send()
                .await
                .map_err(|e| format!("Request failed: {}", e))?;

            if !response.status().is_success() {
                return Err(format!("GitHub API returned status: {}", response.status()));
            }

            response
                .json::<GitHubRelease>()
                .await
                .map_err(|e| format!("Failed to parse release info: {}", e))?
        }
        UpdateChannel::Beta => {
            let response = client
                .get(GITHUB_RELEASES_API_URL)
                .send()
                .await
                .map_err(|e| format!("Request failed: {}", e))?;

            if !response.status().is_success() {
                return Err(format!("GitHub API returned status: {}", response.status()));
            }

            let releases: Vec<GitHubRelease> = response
                .json()
                .await
                .map_err(|e| format!("Failed to parse releases: {}", e))?;

            // 跳过 rolling `preview` 镜像标签与非语义化标签，选择最高版本的有效 pre-release
            select_latest_prerelease(releases)
                .ok_or_else(|| "No valid pre-release found on GitHub".to_string())?
        }
    };

    let latest_version = normalize_version_str(&release.tag_name).to_string();
    let current_version = CURRENT_VERSION.to_string();
    let has_update = compare_versions_for_channel(&latest_version, &current_version, channel);

    if has_update {
        logger::log_info(&format!(
            "New version found (API {:?}): {} (Current: {})",
            channel, latest_version, current_version
        ));
    } else {
        logger::log_info(&format!(
            "Up to date (API {:?}): {} (Matches {})",
            channel, current_version, latest_version
        ));
    }

    let updater_json_url = find_updater_json_asset_url(&release).or_else(|| match channel {
        UpdateChannel::Beta => Some(PREVIEW_UPDATER_JSON_URL.to_string()),
        UpdateChannel::Stable => Some(STABLE_UPDATER_JSON_URL.to_string()),
    });

    Ok(UpdateInfo {
        current_version,
        latest_version,
        has_update,
        download_url: release.html_url,
        release_notes: release.body.unwrap_or_default(),
        published_at: release
            .published_at
            .unwrap_or_else(|| Utc::now().to_rfc3339()),
        source: Some(format!("GitHub API ({:?})", channel)),
        proxy_url: None,
        channel: Some(channel),
        updater_json_url,
    })
}

#[derive(Deserialize)]
struct PackageJson {
    version: String,
}

async fn check_static_url(url: &str, source_name: &str) -> Result<UpdateInfo, String> {
    let client = create_client().await?;

    logger::log_info(&format!("Checking for updates via {}...", source_name));

    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;

    if !response.status().is_success() {
        return Err(format!(
            "{} returned status: {}",
            source_name,
            response.status()
        ));
    }

    let package_json: PackageJson = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse package.json: {}", e))?;

    let latest_version = normalize_version_str(&package_json.version).to_string();
    let current_version = CURRENT_VERSION.to_string();
    let has_update =
        compare_versions_for_channel(&latest_version, &current_version, UpdateChannel::Stable);

    if has_update {
        logger::log_info(&format!(
            "New version found ({}): {} (Current: {})",
            source_name, latest_version, current_version
        ));
    } else {
        logger::log_info(&format!(
            "Up to date ({}): {} (Matches {})",
            source_name, current_version, latest_version
        ));
    }

    // fallback sources generally don't provide release notes or download specific URL, construct generic
    let download_url = "https://github.com/lbjlaq/Antigravity-Manager/releases/latest".to_string();
    let release_notes = format!(
        "New version detected via {}. Please check release page for details.",
        source_name
    );

    Ok(UpdateInfo {
        current_version,
        latest_version,
        has_update,
        download_url,
        release_notes,
        published_at: Utc::now().to_rfc3339(), // Approximate time
        source: Some(source_name.to_string()),
        proxy_url: None,
        channel: Some(UpdateChannel::Stable),
        updater_json_url: Some(STABLE_UPDATER_JSON_URL.to_string()),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreReleaseId {
    Numeric(u64),
    AlphaNumeric(String),
}

impl Ord for PreReleaseId {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::AlphaNumeric(a), Self::AlphaNumeric(b)) => a.cmp(b),
            // SemVer 2.0.0 §11.4.3: numeric identifiers always have lower precedence
            (Self::Numeric(_), Self::AlphaNumeric(_)) => std::cmp::Ordering::Less,
            (Self::AlphaNumeric(_), Self::Numeric(_)) => std::cmp::Ordering::Greater,
        }
    }
}

impl PartialOrd for PreReleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSemver {
    core: Vec<u32>,
    pre: Option<Vec<PreReleaseId>>,
}

fn normalize_version_str(v: &str) -> &str {
    let trimmed = v.trim();
    trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed)
}

fn parse_semver(v: &str) -> Option<ParsedSemver> {
    let clean = normalize_version_str(v);
    if clean.is_empty() {
        return None;
    }
    // Strip optional build metadata (+...) per SemVer 2.0.0
    let without_build = clean.split_once('+').map(|(s, _)| s).unwrap_or(clean);
    let (main_part, pre_part) = match without_build.split_once('-') {
        Some((m, p)) => (m, Some(p)),
        None => (without_build, None),
    };

    if main_part.is_empty() {
        return None;
    }

    let mut core = Vec::new();
    for seg in main_part.split('.') {
        if seg.is_empty() {
            return None;
        }
        core.push(seg.parse::<u32>().ok()?);
    }

    let pre = match pre_part {
        None => None,
        Some(p) => {
            if p.is_empty() {
                return None;
            }
            let mut ids = Vec::new();
            for seg in p.split('.') {
                if seg.is_empty() {
                    return None;
                }
                if seg.bytes().all(|b| b.is_ascii_digit()) {
                    ids.push(PreReleaseId::Numeric(seg.parse::<u64>().ok()?));
                } else {
                    ids.push(PreReleaseId::AlphaNumeric(seg.to_ascii_lowercase()));
                }
            }
            Some(ids)
        }
    };

    Some(ParsedSemver { core, pre })
}

fn compare_core_versions(latest: &[u32], current: &[u32]) -> std::cmp::Ordering {
    for i in 0..latest.len().max(current.len()) {
        let l = latest.get(i).copied().unwrap_or(0);
        let c = current.get(i).copied().unwrap_or(0);
        match l.cmp(&c) {
            std::cmp::Ordering::Equal => continue,
            ord => return ord,
        }
    }
    std::cmp::Ordering::Equal
}

fn compare_prerelease(latest: &[PreReleaseId], current: &[PreReleaseId]) -> std::cmp::Ordering {
    for (l, c) in latest.iter().zip(current.iter()) {
        match l.cmp(c) {
            std::cmp::Ordering::Equal => continue,
            ord => return ord,
        }
    }
    latest.len().cmp(&current.len())
}

fn compare_parsed_semver_standard(latest: &ParsedSemver, current: &ParsedSemver) -> bool {
    match compare_core_versions(&latest.core, &current.core) {
        std::cmp::Ordering::Greater => return true,
        std::cmp::Ordering::Less => return false,
        std::cmp::Ordering::Equal => {}
    }

    match (&latest.pre, &current.pre) {
        (None, Some(_)) => true,  // e.g. latest 4.8.1 正式版 > current 4.8.1-beta.2
        (Some(_), None) => false, // e.g. latest 4.8.1-beta.2 < current 4.8.1 正式版
        (Some(l_pre), Some(c_pre)) => {
            compare_prerelease(l_pre, c_pre) == std::cmp::Ordering::Greater
        }
        (None, None) => false,
    }
}

fn compare_parsed_semver_for_channel(
    latest: &ParsedSemver,
    current: &ParsedSemver,
    channel: UpdateChannel,
) -> bool {
    // Channel version ordering invariants (strict partial order per channel => cycle-free):
    // - Stable channel:
    //   * Never offers any pre-release build (`latest.pre.is_some()` => false).
    //   * Accepts higher core stable builds and same-core stable builds when currently on a
    //     pre-release (allowing beta users who switch back to Stable to settle onto X.Y.Z).
    // - Beta channel:
    //   * This project continues shipping same-core beta builds after a stable tag (e.g.
    //     `5.0.6` -> `5.0.6-beta.5`..`5.0.6-beta.8`).
    //   * Higher core version (`latest.core > current.core`) is always an update (both
    //     `5.0.7-beta.1` and `5.0.7`).
    //   * Lower core version (`latest.core < current.core`) is never an update (no downgrade).
    //   * Equal core version defines strict total order: `X.Y.Z < X.Y.Z-alpha.* < X.Y.Z-beta.*`
    //     so `5.0.6` -> `5.0.6-beta.8` is allowed, `5.0.6-beta.8` -> `5.0.6-beta.8` is false,
    //     `5.0.6-beta.8` -> `5.0.6-beta.9` is allowed, and `5.0.6-beta.8` -> `5.0.6` is false
    //     to guarantee anti-symmetry and prevent update loops within Beta channel.
    match channel {
        UpdateChannel::Stable => {
            if latest.pre.is_some() {
                return false;
            }
            compare_parsed_semver_standard(latest, current)
        }
        UpdateChannel::Beta => {
            match compare_core_versions(&latest.core, &current.core) {
                std::cmp::Ordering::Greater => return true,
                std::cmp::Ordering::Less => return false,
                std::cmp::Ordering::Equal => {}
            }

            match (&latest.pre, &current.pre) {
                (Some(_), None) => true,  // e.g. Beta channel: 5.0.6 -> 5.0.6-beta.8
                (None, Some(_)) => false, // Prevent 5.0.6 <-> 5.0.6-beta.N loop in Beta channel
                (Some(l_pre), Some(c_pre)) => {
                    compare_prerelease(l_pre, c_pre) == std::cmp::Ordering::Greater
                }
                (None, None) => false,
            }
        }
    }
}

/// Compare two semantic versions using standard SemVer precedence
/// (supports pre-release tags like "4.8.1-beta.2" vs "4.8.1-beta.1").
pub fn compare_versions(latest: &str, current: &str) -> bool {
    let (Some(latest_parsed), Some(current_parsed)) = (parse_semver(latest), parse_semver(current))
    else {
        return false;
    };
    compare_parsed_semver_standard(&latest_parsed, &current_parsed)
}

/// Channel-aware version comparison shared by update detection and Tauri native updater.
pub fn compare_versions_for_channel(latest: &str, current: &str, channel: UpdateChannel) -> bool {
    let (Some(latest_parsed), Some(current_parsed)) = (parse_semver(latest), parse_semver(current))
    else {
        return false;
    };
    compare_parsed_semver_for_channel(&latest_parsed, &current_parsed, channel)
}

/// Return the default `updater.json` endpoint URL for the given update channel.
pub fn default_updater_json_url(channel: UpdateChannel) -> &'static str {
    match channel {
        UpdateChannel::Beta => PREVIEW_UPDATER_JSON_URL,
        UpdateChannel::Stable => STABLE_UPDATER_JSON_URL,
    }
}

/// Resolve the effective update channel and target `updater.json` endpoint for native checks.
pub fn resolve_native_update_target(
    explicit_channel: Option<UpdateChannel>,
    explicit_endpoint: Option<&str>,
    persisted_channel: UpdateChannel,
) -> (UpdateChannel, String) {
    let effective_channel = explicit_channel.unwrap_or(persisted_channel);
    let target_endpoint = explicit_endpoint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| default_updater_json_url(effective_channel).to_string());
    (effective_channel, target_endpoint)
}

/// Check if enough time has passed since last check
/// Pure decision helper for automatic update checks with explicit silent-mode flag.
pub fn should_check_for_updates_with_silent(settings: &UpdateSettings, silent_mode: bool) -> bool {
    if silent_mode || !settings.auto_check {
        return false;
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let elapsed_hours = (now - settings.last_check_time) / 3600;
    let interval = if settings.check_interval_hours > 0 {
        settings.check_interval_hours
    } else {
        DEFAULT_CHECK_INTERVAL_HOURS
    };
    elapsed_hours >= interval
}

pub fn should_check_for_updates(settings: &UpdateSettings) -> bool {
    should_check_for_updates_with_silent(settings, crate::modules::config::is_silent_mode_enabled())
}

/// Load update settings from config file
pub fn load_update_settings() -> Result<UpdateSettings, String> {
    let data_dir = crate::modules::account::get_data_dir()
        .map_err(|e| format!("Failed to get data dir: {}", e))?;
    let settings_path = data_dir.join("update_settings.json");

    if !settings_path.exists() {
        return Ok(UpdateSettings::default());
    }

    let content = std::fs::read_to_string(&settings_path)
        .map_err(|e| format!("Failed to read settings file: {}", e))?;

    serde_json::from_str(&content).map_err(|e| format!("Failed to parse settings: {}", e))
}

/// Save update settings to config file
pub fn save_update_settings(settings: &UpdateSettings) -> Result<(), String> {
    let data_dir = crate::modules::account::get_data_dir()
        .map_err(|e| format!("Failed to get data dir: {}", e))?;
    let settings_path = data_dir.join("update_settings.json");

    let content = serde_json::to_string_pretty(settings)
        .map_err(|e| format!("Failed to serialize settings: {}", e))?;

    std::fs::write(&settings_path, content)
        .map_err(|e| format!("Failed to write settings file: {}", e))
}

/// 读取现有设置、应用补丁后落盘，返回合并后的完整设置。
///
/// 配置文件尚不存在时 `load_update_settings` 会返回按构建版本推导的默认值，
/// 因此首次保存同样能产出完整、合法的配置。空补丁一律拒绝，避免两条传输链路
/// （Web / Tauri）出现“字段名拼错但静默成功”的假象。
pub fn patch_update_settings(patch: UpdateSettingsPatch) -> Result<UpdateSettings, String> {
    if patch.is_empty() {
        return Err(
            "Empty update settings patch: expected at least one field to update".to_string(),
        );
    }

    let mut settings = load_update_settings()?;
    settings.apply_patch(patch);
    save_update_settings(&settings)?;
    Ok(settings)
}

/// Update last check time
pub fn update_last_check_time() -> Result<(), String> {
    let mut settings = load_update_settings()?;
    settings.last_check_time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    save_update_settings(&settings)
}

/// Detect if the app was installed via Homebrew Cask (macOS only)
pub fn is_homebrew_installed() -> bool {
    #[cfg(target_os = "macos")]
    {
        let caskroom_paths = [
            "/opt/homebrew/Caskroom/antigravity-tools",
            "/usr/local/Caskroom/antigravity-tools",
        ];

        for path in &caskroom_paths {
            if std::path::Path::new(path).exists() {
                logger::log_info(&format!("Detected Homebrew Cask installation at: {}", path));
                return true;
            }
        }
    }

    false
}

/// Detect if the app is currently running as an AppImage (Linux only).
///
/// The AppImage runtime always sets the `APPIMAGE` environment variable to the
/// absolute path of the source `.AppImage` file before mounting and executing the
/// bundled application. This is the canonical way to detect an AppImage execution
/// context without inspecting the filesystem.
///
/// This is used to gate Tauri's native auto-updater on Linux: Tauri's updater plugin
/// only supports AppImage bundles on Linux. Attempting to use it on RPM/DEB-installed
/// binaries results in an `ENOEXEC` error because the downloaded artifact is an
/// AppImage that cannot be executed without FUSE support (or proper permissions).
pub fn is_appimage_running() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::env::var("APPIMAGE").is_ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Homebrew Cask 仅跟踪稳定版，Beta 通道不允许走 `brew upgrade --cask`
pub fn can_use_brew_upgrade(channel: UpdateChannel) -> bool {
    channel != UpdateChannel::Beta
}

/// Execute `brew upgrade --cask antigravity-tools` with timeout (macOS only)
#[cfg(not(target_os = "macos"))]
pub async fn brew_upgrade_cask() -> Result<String, String> {
    Err("brew_not_supported".to_string())
}

#[cfg(target_os = "macos")]
pub async fn brew_upgrade_cask() -> Result<String, String> {
    let channel = load_update_settings().unwrap_or_default().update_channel;
    if !can_use_brew_upgrade(channel) {
        logger::log_warn(
            "Rejected Homebrew Cask upgrade while update_channel is Beta (Cask only tracks stable releases)",
        );
        return Err("brew_beta_not_supported".to_string());
    }

    logger::log_info("Starting Homebrew Cask upgrade for antigravity-tools...");

    // Find brew binary
    let brew_path = if std::path::Path::new("/opt/homebrew/bin/brew").exists() {
        "/opt/homebrew/bin/brew"
    } else if std::path::Path::new("/usr/local/bin/brew").exists() {
        "/usr/local/bin/brew"
    } else {
        return Err("brew_not_found".to_string());
    };

    // 3 min timeout to prevent hanging
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(180),
        tokio::process::Command::new(brew_path)
            .args(["upgrade", "--cask", "antigravity-tools"])
            .output(),
    )
    .await;

    let output = match result {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => {
            logger::log_error(&format!("Failed to execute brew upgrade: {}", e));
            return Err("brew_exec_failed".to_string());
        }
        Err(_) => {
            logger::log_error("Homebrew upgrade timed out after 3 minutes");
            return Err("brew_timeout".to_string());
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    if output.status.success() {
        logger::log_info(&format!("Homebrew upgrade succeeded: {}", stdout));
        Ok(stdout)
    } else {
        logger::log_error(&format!(
            "brew upgrade failed - stdout: {} stderr: {}",
            stdout, stderr
        ));
        // Return structured error key for frontend i18n
        if stderr.contains("already installed") || stdout.contains("already installed") {
            Err("brew_already_latest".to_string())
        } else {
            Err("brew_upgrade_failed".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compare_versions() {
        assert!(compare_versions("3.3.36", "3.3.35"));
        assert!(compare_versions("3.4.0", "3.3.35"));
        assert!(compare_versions("4.0.3", "3.3.35"));
        assert!(!compare_versions("3.3.34", "3.3.35"));
        assert!(!compare_versions("3.3.35", "3.3.35"));

        // Pre-release tests
        assert!(compare_versions("4.8.1-beta.2", "4.8.1-beta.1"));
        assert!(!compare_versions("4.8.1-beta.1", "4.8.1-beta.2"));
        assert!(compare_versions("4.8.1", "4.8.1-beta.2")); // 正式版 > 预发布版
        assert!(!compare_versions("4.8.1-beta.2", "4.8.1"));
        assert!(compare_versions("4.8.2-beta.1", "4.8.1"));
    }

    #[test]
    fn test_apply_patch_preserves_unspecified_fields() {
        let mut settings = UpdateSettings {
            auto_check: true,
            last_check_time: 1_700_000_000,
            check_interval_hours: 6,
            update_channel: UpdateChannel::Beta,
        };

        settings.apply_patch(UpdateSettingsPatch {
            auto_check: Some(false),
            ..Default::default()
        });

        assert!(!settings.auto_check);
        assert_eq!(settings.last_check_time, 1_700_000_000);
        assert_eq!(settings.check_interval_hours, 6);
        assert_eq!(settings.update_channel, UpdateChannel::Beta);
    }

    #[test]
    fn test_update_settings_patch_only_contains_provided_fields() {
        let patch: UpdateSettingsPatch = serde_json::from_value(serde_json::json!({
            "update_channel": "beta"
        }))
        .expect("partial patch should deserialize");

        assert!(!patch.is_empty());
        assert_eq!(patch.auto_check, None);
        assert_eq!(patch.last_check_time, None);
        assert_eq!(patch.update_channel, Some(UpdateChannel::Beta));

        let empty: UpdateSettingsPatch = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn test_patch_update_settings_rejects_empty_patch() {
        // 空补丁在触达磁盘前即被拒绝，不依赖数据目录环境
        assert!(patch_update_settings(UpdateSettingsPatch::default()).is_err());
    }

    #[test]
    fn test_should_check_for_updates() {
        let mut settings = UpdateSettings::default();
        assert!(should_check_for_updates_with_silent(&settings, false));
        assert!(!should_check_for_updates_with_silent(&settings, true));

        settings.last_check_time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert!(!should_check_for_updates_with_silent(&settings, false));

        settings.auto_check = false;
        assert!(!should_check_for_updates_with_silent(&settings, false));
    }

    #[test]
    fn test_can_use_brew_upgrade_rejects_beta() {
        assert!(can_use_brew_upgrade(UpdateChannel::Stable));
        assert!(!can_use_brew_upgrade(UpdateChannel::Beta));
    }

    #[test]
    fn test_compare_versions_for_channel_beta_matrix() {
        // Stable build switching to Beta channel must detect same-core beta builds
        assert!(compare_versions_for_channel(
            "5.0.6-beta.8",
            "5.0.6",
            UpdateChannel::Beta
        ));
        assert!(compare_versions_for_channel(
            "v5.0.6-beta.8",
            "5.0.6",
            UpdateChannel::Beta
        ));
        assert!(compare_versions_for_channel(
            "5.0.6-beta.1",
            "5.0.6",
            UpdateChannel::Beta
        ));

        // Already on 5.0.6-beta.8 must not re-prompt or downgrade
        assert!(!compare_versions_for_channel(
            "5.0.6-beta.8",
            "5.0.6-beta.8",
            UpdateChannel::Beta
        ));
        assert!(!compare_versions_for_channel(
            "5.0.6-beta.7",
            "5.0.6-beta.8",
            UpdateChannel::Beta
        ));
        assert!(!compare_versions_for_channel(
            "5.0.6",
            "5.0.6-beta.8",
            UpdateChannel::Beta
        ));
        assert!(!compare_versions_for_channel(
            "5.0.5-beta.11",
            "5.0.6",
            UpdateChannel::Beta
        ));
        assert!(!compare_versions_for_channel(
            "5.0.6-beta.8",
            "5.0.7",
            UpdateChannel::Beta
        ));

        // Forward progression on Beta channel: higher beta number, higher core beta, higher core stable
        assert!(compare_versions_for_channel(
            "5.0.6-beta.9",
            "5.0.6-beta.8",
            UpdateChannel::Beta
        ));
        assert!(compare_versions_for_channel(
            "5.0.6-beta.10",
            "5.0.6-beta.9",
            UpdateChannel::Beta
        ));
        assert!(compare_versions_for_channel(
            "5.0.7-beta.1",
            "5.0.6-beta.8",
            UpdateChannel::Beta
        ));
        assert!(compare_versions_for_channel(
            "5.0.7",
            "5.0.6-beta.8",
            UpdateChannel::Beta
        ));
        assert!(compare_versions_for_channel(
            "5.0.7-beta.1",
            "5.0.6",
            UpdateChannel::Beta
        ));
        assert!(compare_versions_for_channel(
            "5.0.7",
            "5.0.6",
            UpdateChannel::Beta
        ));
        assert!(!compare_versions_for_channel(
            "5.0.6",
            "5.0.6",
            UpdateChannel::Beta
        ));
    }

    #[test]
    fn test_compare_versions_for_channel_stable_matrix() {
        // Stable channel must NEVER suggest pre-release builds
        assert!(!compare_versions_for_channel(
            "5.0.6-beta.8",
            "5.0.6",
            UpdateChannel::Stable
        ));
        assert!(!compare_versions_for_channel(
            "5.0.7-beta.1",
            "5.0.6",
            UpdateChannel::Stable
        ));
        assert!(!compare_versions_for_channel(
            "5.0.6-beta.9",
            "5.0.6-beta.8",
            UpdateChannel::Stable
        ));

        // Stable channel upgrades to newer stable, and lets beta builds settle back to same-core stable
        assert!(compare_versions_for_channel(
            "5.0.7",
            "5.0.6",
            UpdateChannel::Stable
        ));
        assert!(compare_versions_for_channel(
            "5.0.6",
            "5.0.6-beta.8",
            UpdateChannel::Stable
        ));
        assert!(compare_versions_for_channel(
            "5.0.7",
            "5.0.6-beta.8",
            UpdateChannel::Stable
        ));

        // Equal or older stable must not prompt
        assert!(!compare_versions_for_channel(
            "5.0.6",
            "5.0.6",
            UpdateChannel::Stable
        ));
        assert!(!compare_versions_for_channel(
            "5.0.5",
            "5.0.6",
            UpdateChannel::Stable
        ));
    }

    #[test]
    fn test_compare_versions_for_channel_is_antisymmetric_and_rejects_invalid_tags() {
        let versions = [
            "5.0.5",
            "5.0.5-beta.11",
            "5.0.6",
            "5.0.6-alpha.1",
            "5.0.6-beta.1",
            "5.0.6-beta.8",
            "5.0.6-beta.9",
            "5.0.6-beta.10",
            "5.0.6-rc.1",
            "5.0.7-beta.1",
            "5.0.7",
        ];

        for channel in [UpdateChannel::Stable, UpdateChannel::Beta] {
            for a in versions {
                assert!(
                    !compare_versions_for_channel(a, a, channel),
                    "irreflexivity violated for {} on {:?}",
                    a,
                    channel
                );
                for b in versions {
                    assert!(
                        !(compare_versions_for_channel(a, b, channel)
                            && compare_versions_for_channel(b, a, channel)),
                        "update loop detected between {} and {} on {:?}",
                        a,
                        b,
                        channel
                    );
                }
            }
        }

        // Non-semver tags such as rolling `preview` or sub-crate tags must never trigger updates
        for bad in ["preview", "", "am-v0.0.14", "v5.0.x", "5.0.6-"] {
            assert!(!compare_versions(bad, "5.0.6"));
            assert!(!compare_versions("5.0.6", bad));
            assert!(!compare_versions_for_channel(
                bad,
                "5.0.6",
                UpdateChannel::Beta
            ));
            assert!(!compare_versions_for_channel(
                bad,
                "5.0.6",
                UpdateChannel::Stable
            ));
        }
    }

    #[test]
    fn test_select_latest_prerelease_skips_preview_and_non_semver_tags() {
        let releases = vec![
            GitHubRelease {
                tag_name: "preview".to_string(),
                html_url: "https://example.com/releases/tag/preview".to_string(),
                body: Some("rolling mirror".to_string()),
                published_at: None,
                draft: false,
                prerelease: true,
                assets: vec![GitHubReleaseAsset {
                    name: "updater.json".to_string(),
                    browser_download_url: "https://example.com/preview/updater.json".to_string(),
                }],
            },
            GitHubRelease {
                tag_name: "am-v0.0.14".to_string(),
                html_url: "https://example.com/releases/tag/am-v0.0.14".to_string(),
                body: None,
                published_at: None,
                draft: false,
                prerelease: true,
                assets: vec![GitHubReleaseAsset {
                    name: "updater.json".to_string(),
                    browser_download_url: "https://example.com/am/updater.json".to_string(),
                }],
            },
            GitHubRelease {
                tag_name: "v5.0.6-beta.7".to_string(),
                html_url: "https://example.com/releases/tag/v5.0.6-beta.7".to_string(),
                body: None,
                published_at: None,
                draft: false,
                prerelease: true,
                assets: vec![GitHubReleaseAsset {
                    name: "updater.json".to_string(),
                    browser_download_url: "https://example.com/v5.0.6-beta.7/updater.json"
                        .to_string(),
                }],
            },
            GitHubRelease {
                tag_name: "v5.0.6-beta.9".to_string(),
                html_url: "https://example.com/releases/tag/v5.0.6-beta.9".to_string(),
                body: None,
                published_at: None,
                draft: true,
                prerelease: true,
                assets: vec![GitHubReleaseAsset {
                    name: "updater.json".to_string(),
                    browser_download_url: "https://example.com/v5.0.6-beta.9/updater.json"
                        .to_string(),
                }],
            },
            GitHubRelease {
                tag_name: "v5.0.6-beta.8".to_string(),
                html_url: "https://example.com/releases/tag/v5.0.6-beta.8".to_string(),
                body: None,
                published_at: None,
                draft: false,
                prerelease: true,
                assets: vec![GitHubReleaseAsset {
                    name: "updater.json".to_string(),
                    browser_download_url: "https://example.com/v5.0.6-beta.8/updater.json"
                        .to_string(),
                }],
            },
            GitHubRelease {
                tag_name: "v5.0.7".to_string(),
                html_url: "https://example.com/releases/tag/v5.0.7".to_string(),
                body: None,
                published_at: None,
                draft: false,
                prerelease: false,
                assets: vec![GitHubReleaseAsset {
                    name: "updater.json".to_string(),
                    browser_download_url: "https://example.com/v5.0.7/updater.json".to_string(),
                }],
            },
        ];

        let selected_url = select_prerelease_updater_json_url(&releases)
            .expect("should select versioned prerelease updater.json");
        assert_eq!(
            selected_url,
            "https://example.com/v5.0.6-beta.8/updater.json"
        );

        let selected_release =
            select_latest_prerelease(releases).expect("should select highest valid prerelease");
        assert_eq!(selected_release.tag_name, "v5.0.6-beta.8");
    }

    #[test]
    fn test_resolve_native_update_target_honors_channel_and_endpoint() {
        assert_eq!(
            resolve_native_update_target(Some(UpdateChannel::Beta), None, UpdateChannel::Stable),
            (UpdateChannel::Beta, PREVIEW_UPDATER_JSON_URL.to_string())
        );
        assert_eq!(
            resolve_native_update_target(
                Some(UpdateChannel::Beta),
                Some(" https://example.com/v5.0.6-beta.8/updater.json "),
                UpdateChannel::Stable
            ),
            (
                UpdateChannel::Beta,
                "https://example.com/v5.0.6-beta.8/updater.json".to_string()
            )
        );
        assert_eq!(
            resolve_native_update_target(None, Some("   "), UpdateChannel::Beta),
            (UpdateChannel::Beta, PREVIEW_UPDATER_JSON_URL.to_string())
        );
        assert_eq!(
            resolve_native_update_target(None, None, UpdateChannel::Stable),
            (UpdateChannel::Stable, STABLE_UPDATER_JSON_URL.to_string())
        );
    }
}
