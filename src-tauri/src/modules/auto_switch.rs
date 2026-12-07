use crate::models::{Account, ActiveClientsStatus, QuotaData};
use crate::modules::{account, config, logger, process};
use once_cell::sync::Lazy;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Instant;

/// 自动热切换防抖/冷却时间：60 秒（按目标客户端独立计冷却）
const AUTO_SWITCH_COOLDOWN_SECS: u64 = 60;

/// 记录各目标客户端上次自动热切换时间戳，避免因瞬时错误或网络波动引发震荡连续换号
static LAST_AUTO_SWITCH_BY_TARGET: Lazy<Mutex<HashMap<String, Instant>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
static AUTO_SWITCH_RUN_LOCK: Lazy<tokio::sync::Mutex<()>> =
    Lazy::new(|| tokio::sync::Mutex::new(()));

/// 规范化自动切换目标客户端列表，保底顺序 classic -> ide -> acp -> agy，空配置回退 ["classic"]
pub fn normalize_auto_switch_targets(raw: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    for item in raw {
        match item.trim().to_lowercase().as_str() {
            "classic" => {
                seen.insert("classic");
            }
            "ide" => {
                seen.insert("ide");
            }
            "acp" | "plugin" | "ide-plugin" => {
                seen.insert("acp");
            }
            "agy" | "cli" => {
                seen.insert("agy");
            }
            _ => {}
        }
    }
    if seen.is_empty() {
        return crate::models::config::default_classic_auto_switch_targets();
    }
    ["classic", "ide", "acp", "agy"]
        .into_iter()
        .filter(|t| seen.contains(t))
        .map(str::to_string)
        .collect()
}

fn target_display_name(target: &str) -> &'static str {
    match target {
        "classic" => "经典款",
        "ide" => "Antigravity IDE",
        "acp" => "IDE 插件 (ACP)",
        "agy" => "agy CLI",
        _ => "Antigravity",
    }
}

fn is_target_cooldown_active(target: &str) -> bool {
    let guard = LAST_AUTO_SWITCH_BY_TARGET
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard
        .get(target)
        .is_some_and(|t| t.elapsed().as_secs() < AUTO_SWITCH_COOLDOWN_SECS)
}

fn record_target_switch_now(target: &str) {
    let mut guard = LAST_AUTO_SWITCH_BY_TARGET
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.insert(target.to_string(), Instant::now());
}

#[cfg(test)]
type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

#[cfg(test)]
trait AutoSwitchTestSeam: Send + Sync {
    fn load_app_config(&self) -> Result<crate::models::AppConfig, String>;
    fn is_antigravity_running(&self, client: Option<&str>) -> bool;
    fn is_process_running_by_name(&self, name: &str) -> bool;
    fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String>;
    fn list_accounts(&self) -> Result<Vec<Account>, String>;
    fn switch_account<'a>(
        &'a self,
        account_id: &'a str,
        target: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), String>>;
}

#[cfg(test)]
static TEST_AUTO_SWITCH_SEAM: Lazy<Mutex<Option<std::sync::Arc<dyn AutoSwitchTestSeam>>>> =
    Lazy::new(|| Mutex::new(None));

#[cfg(test)]
fn clear_target_cooldowns_for_test() {
    let mut guard = LAST_AUTO_SWITCH_BY_TARGET
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.clear();
}

#[cfg(test)]
struct TestSeamGuard;

#[cfg(test)]
impl Drop for TestSeamGuard {
    fn drop(&mut self) {
        let mut guard = TEST_AUTO_SWITCH_SEAM
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = None;
        clear_target_cooldowns_for_test();
    }
}

#[cfg(test)]
fn install_test_seam(seam: std::sync::Arc<dyn AutoSwitchTestSeam>) -> TestSeamGuard {
    clear_target_cooldowns_for_test();
    let mut guard = TEST_AUTO_SWITCH_SEAM
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some(seam);
    TestSeamGuard
}

#[cfg(not(test))]
struct RuntimeEnv;

#[cfg(not(test))]
impl RuntimeEnv {
    #[inline]
    fn current() -> Self {
        Self
    }

    #[inline]
    fn load_app_config(&self) -> Result<crate::models::AppConfig, String> {
        config::load_app_config()
    }

    #[inline]
    fn is_antigravity_running(&self, client: Option<&str>) -> bool {
        process::is_antigravity_running(client)
    }

    #[inline]
    fn is_process_running_by_name(&self, name: &str) -> bool {
        process::is_process_running_by_name(name)
    }

    #[inline]
    fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String> {
        account::detect_active_clients_status()
    }

    #[inline]
    fn list_accounts(&self) -> Result<Vec<Account>, String> {
        account::list_accounts()
    }

    #[inline]
    async fn switch_account(
        &self,
        account_id: &str,
        target: Option<&str>,
        integration: &crate::modules::integration::SystemManager,
    ) -> Result<(), String> {
        account::switch_account(account_id, target, integration).await
    }
}

#[cfg(test)]
struct RuntimeEnv {
    seam: Option<std::sync::Arc<dyn AutoSwitchTestSeam>>,
}

#[cfg(test)]
impl RuntimeEnv {
    fn current() -> Self {
        let seam = TEST_AUTO_SWITCH_SEAM
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Self { seam }
    }

    fn load_app_config(&self) -> Result<crate::models::AppConfig, String> {
        match self.seam {
            Some(ref seam) => seam.load_app_config(),
            None => config::load_app_config(),
        }
    }

    fn is_antigravity_running(&self, client: Option<&str>) -> bool {
        match self.seam {
            Some(ref seam) => seam.is_antigravity_running(client),
            None => process::is_antigravity_running(client),
        }
    }

    fn is_process_running_by_name(&self, name: &str) -> bool {
        match self.seam {
            Some(ref seam) => seam.is_process_running_by_name(name),
            None => process::is_process_running_by_name(name),
        }
    }

    fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String> {
        match self.seam {
            Some(ref seam) => seam.detect_active_clients_status(),
            None => account::detect_active_clients_status(),
        }
    }

    fn list_accounts(&self) -> Result<Vec<Account>, String> {
        match self.seam {
            Some(ref seam) => seam.list_accounts(),
            None => account::list_accounts(),
        }
    }

    async fn switch_account(
        &self,
        account_id: &str,
        target: Option<&str>,
        integration: &crate::modules::integration::SystemManager,
    ) -> Result<(), String> {
        match self.seam {
            Some(ref seam) => seam.switch_account(account_id, target).await,
            None => account::switch_account(account_id, target, integration).await,
        }
    }
}

fn active_account_id_for_target(
    target: &str,
    status: &ActiveClientsStatus,
    classic_running: bool,
    ide_running: bool,
) -> Option<String> {
    match target {
        "classic" if classic_running => status.classic_account_id.clone(),
        "ide" if ide_running => status.ide_account_id.clone(),
        "acp" => status.acp_account_id.clone(),
        "agy" => status.agy_account_id.clone(),
        _ => None,
    }
}

/// 为指定目标客户端挑选最佳候选账号；当 `agy` 与运行中的桌面端共享钥匙串时，优先对齐桌面端健康账号避免互相顶号
pub fn select_candidate_for_target(
    target: &str,
    current_id: &str,
    accounts: &[Account],
    threshold: i32,
    monitored_models: &[String],
    running_desktop_account_ids: &[&str],
) -> Option<Account> {
    if target == "agy" {
        let now_ts = chrono::Utc::now().timestamp();
        for &desktop_id in running_desktop_account_ids {
            if desktop_id == current_id {
                continue;
            }
            if let Some(acc) = accounts.iter().find(|acc| {
                acc.id == desktop_id
                    && !acc.disabled
                    && !acc.banned
                    && !acc.is_validation_block_active(now_ts)
                    && !is_account_depleted(acc, threshold, monitored_models)
            }) {
                return Some(acc.clone());
            }
        }
    }
    find_best_candidate(current_id, accounts, threshold, monitored_models)
}

fn fraction_to_pct_floor(fraction: f64) -> i32 {
    ((fraction * 100.0) + 1e-6).floor().clamp(0.0, 100.0) as i32
}

/// 提取指定模型大类（Gemini 或 第三方模型/Claude）的有效可用配额百分比 (0-100)
pub fn get_category_percentage(quota: &QuotaData, category: &str) -> Option<i32> {
    let cat = category.to_lowercase();
    let is_claude = cat.contains("claude") || cat.contains("gpt") || cat.contains("third");
    let is_gemini = cat.contains("gemini") || (!is_claude && cat == "gemini");

    // 1. 优先从双窗口 quota_groups 提取，综合周配额与 5H 配额取较短板 min(weekly, 5h)
    if let Some(ref groups) = quota.quota_groups {
        let known_codenames: Vec<String> = quota
            .models
            .iter()
            .filter_map(|m| {
                let nl = m.name.trim().to_lowercase();
                if nl.contains("-disabled") || nl.ends_with("_disabled") {
                    None
                } else {
                    crate::proxy::common::model_mapping::extract_gemini4_codename(&nl)
                }
            })
            .collect();
        for group in groups {
            let is_dedicated_g4 = group.dedicated_g4_codename(&known_codenames).is_some();
            if is_dedicated_g4 {
                continue;
            }
            let is_3p = group.is_third_party();
            let is_target = if is_claude {
                is_3p
            } else if is_gemini {
                !is_3p
            } else {
                false
            };

            if is_target {
                let now_ts = chrono::Utc::now().timestamp();
                // 周配额熔断检查：未过期的周额度 <= 5% 视为枯竭
                let weekly_bucket = group.buckets.iter().find(|b| {
                    let win = format!("{} {}", b.window, b.bucket_id).to_lowercase();
                    (win.contains("week") || win.contains("7d")) && !b.is_expired(now_ts)
                });
                if let Some(b) = weekly_bucket {
                    if b.remaining_fraction <= 0.05 {
                        return Some(0);
                    }
                }

                // 5H 滚动桶
                let five_hour_bucket = group.buckets.iter().find(|b| {
                    let win = format!("{} {}", b.window, b.bucket_id).to_lowercase();
                    (win.contains("5h") || win.contains("hour")) && !b.is_expired(now_ts)
                });

                let weekly_pct = weekly_bucket.map(|b| fraction_to_pct_floor(b.remaining_fraction));
                let five_hour_pct =
                    five_hour_bucket.map(|b| fraction_to_pct_floor(b.remaining_fraction));

                match (weekly_pct, five_hour_pct) {
                    (Some(w), Some(f)) => return Some(w.min(f)),
                    (Some(w), None) => return Some(w),
                    (None, Some(f)) => return Some(f),
                    (None, None) => {}
                }
            }
        }
    }

    // 2. 回退到单模型 models 列表（取同类别未禁用模型的最低可用配额，避免单模型虚高遮蔽短板）
    if is_gemini {
        if let Some(min_pct) = quota
            .models
            .iter()
            .filter(|m| {
                let nl = m.name.trim().to_lowercase();
                !nl.contains("-disabled") && !nl.ends_with("_disabled") && nl.contains("gemini")
            })
            .map(|m| m.percentage)
            .min()
        {
            return Some(min_pct);
        }
    } else if is_claude {
        if let Some(min_pct) = quota
            .models
            .iter()
            .filter(|m| {
                let nl = m.name.trim().to_lowercase();
                !nl.contains("-disabled")
                    && !nl.ends_with("_disabled")
                    && (nl.contains("claude") || nl.contains("gpt"))
            })
            .map(|m| m.percentage)
            .min()
        {
            return Some(min_pct);
        }
    }

    None
}

/// 查找指定模型在配额中的有效剩余百分比 (0-100)
pub fn find_model_percentage(quota: &QuotaData, model_pattern: &str) -> Option<i32> {
    let pat = model_pattern.to_lowercase();

    // 0. 若为大类分类（gemini 或 claude/third_party），直接按算力池大类聚合计算
    if pat == "gemini" || pat == "claude" || pat == "third_party" || pat == "third" {
        return get_category_percentage(quota, &pat);
    }

    // 1. 双窗口周配额检查 (quota_groups 熔断)
    //    若对应分类的周配额已耗尽 (<= 0.01)，则无论 5h 剩余多少，该模型均视为耗尽 (0%)
    if let Some(ref groups) = quota.quota_groups {
        let now_ts = chrono::Utc::now().timestamp();
        let is_gemini_pat = pat.contains("gemini");
        let is_claude_pat = pat.contains("claude") || pat.contains("gpt") || pat.contains("3p");
        let pat_codename = crate::proxy::common::model_mapping::extract_gemini4_codename(&pat);
        let known_codenames: Vec<String> = quota
            .models
            .iter()
            .filter_map(|m| {
                crate::proxy::common::model_mapping::extract_gemini4_codename(
                    &m.name.to_lowercase(),
                )
            })
            .collect();

        for group in groups {
            let group_codename = group.dedicated_g4_codename(&known_codenames);
            let matches_group = if let Some(ref gcode) = group_codename {
                // Dedicated G4 group (e.g. Gemini 4 Argon) only constrains models with that exact codename
                pat_codename.as_deref() == Some(gcode.as_str())
            } else if is_claude_pat {
                group.is_third_party()
            } else if is_gemini_pat {
                !group.is_third_party()
            } else {
                false
            };

            if matches_group {
                for bucket in &group.buckets {
                    let win = format!("{} {}", bucket.window, bucket.bucket_id).to_lowercase();
                    if (win.contains("week") || win.contains("7d"))
                        && !bucket.is_expired(now_ts)
                        && bucket.remaining_fraction <= 0.01
                    {
                        return Some(0);
                    }
                }
            }
        }
    }

    // 2. 查找模型列表中的百分比
    // 2.1 精确匹配
    if let Some(m) = quota.models.iter().find(|m| m.name.to_lowercase() == pat) {
        return Some(m.percentage);
    }

    // 2.2 子串包含匹配 (如 model_pattern = "gemini-3.8-flash" 匹配 "gemini-3.8-flash-high")
    if let Some(m) = quota
        .models
        .iter()
        .find(|m| m.name.to_lowercase().contains(&pat))
    {
        return Some(m.percentage);
    }

    // 2.3 反向包含匹配 (如 model.name = "gemini-3.8-flash" 包含在 "gemini-3.8-flash-tiered" 中)
    if let Some(m) = quota
        .models
        .iter()
        .find(|m| pat.contains(&m.name.to_lowercase()))
    {
        return Some(m.percentage);
    }

    None
}

/// 判断账号是否已被判定为“配额耗尽/不可用”
///
/// * `threshold`: 触发阈值百分比 (0-99)。当监控模型配额 <= threshold 时判定为耗尽
/// * `monitored_models`: 监控模型列表。若非空，任一监控模型低于阈值即判定为耗尽；若为空，则全部核心模型归零才触发
pub fn is_account_depleted(account: &Account, threshold: i32, monitored_models: &[String]) -> bool {
    // 1. 禁用或封禁；验证锁按 until 判断，过期后不再判死。
    if account.disabled
        || account.banned
        || account.is_validation_block_active(chrono::Utc::now().timestamp())
    {
        return true;
    }

    // 2. 无配额数据时不盲目判定为耗尽，避免未初始化时被误切
    let Some(ref q) = account.quota else {
        return false;
    };

    // 3. 403 访问被拒
    if q.is_forbidden {
        return true;
    }

    // 4. 模型级 403：只有所有监控模型都被冻结时才判定整号耗尽；
    //    未配置监控模型时不因单个模型冻结而整号判死。
    if !account.forbidden_models.is_empty()
        && !monitored_models.is_empty()
        && monitored_models
            .iter()
            .all(|model| account.is_model_forbidden(model))
    {
        return true;
    }

    // 5. 用户指定了监控模型：任一监控模型额度 <= threshold 即触发
    if !monitored_models.is_empty() {
        for model_id in monitored_models {
            if let Some(pct) = find_model_percentage(q, model_id) {
                if pct <= threshold {
                    return true;
                }
            }
        }
        return false;
    }

    // 6. 默认回退逻辑：未指定监控模型时，检查所有 Gemini 核心模型
    let gemini_models: Vec<_> = q
        .models
        .iter()
        .filter(|m| {
            let name = m.name.to_lowercase();
            name.contains("gemini")
        })
        .collect();

    if !gemini_models.is_empty() {
        let has_available_gemini = gemini_models.iter().any(|m| m.percentage > threshold);
        if !has_available_gemini {
            return true;
        }
    } else if !q.models.is_empty() {
        let has_any = q.models.iter().any(|m| m.percentage > threshold);
        if !has_any {
            return true;
        }
    } else if let Some(pct) = get_category_percentage(q, "gemini") {
        if pct <= threshold {
            return true;
        }
    }

    false
}

/// 计算候选账号的优选评分（分值越高越优先）
/// 权重层级：订阅等级 (50k-200k) > 有效剩余配额 (0-10000, 每 1% = +100) > LRU 空闲破局 (0-24)
pub fn calculate_candidate_score(account: &Account, monitored_models: &[String]) -> i64 {
    let mut score: i64 = 0;

    // 1. 订阅等级梯队 (Tier Priority)
    if let Some(ref q) = account.quota {
        if let Some(ref tier) = q.subscription_tier {
            match tier.to_uppercase().as_str() {
                "ULTRA" => score += 200_000,
                "PRO" | "ENTERPRISE" => score += 100_000,
                "PLUS" => score += 50_000,
                _ => {}
            }
        }
    }

    // 2. 监控模型配额加权评分（每 1% 权重 100，严格压过最多 24 小时的 LRU 破局分）
    if let Some(ref q) = account.quota {
        if !monitored_models.is_empty() {
            let mut monitored_sum = 0i64;
            let mut count = 0i64;
            for model_id in monitored_models {
                if let Some(pct) = find_model_percentage(q, model_id) {
                    monitored_sum += pct as i64;
                    count += 1;
                }
            }
            if count > 0 {
                score += (monitored_sum / count) * 100;
            } else {
                let max_pct = q
                    .models
                    .iter()
                    .map(|m| m.percentage)
                    .max()
                    .or_else(|| get_category_percentage(q, "gemini"))
                    .unwrap_or(0);
                score += (max_pct as i64) * 100;
            }
        } else {
            let max_pct = q
                .models
                .iter()
                .map(|m| m.percentage)
                .max()
                .or_else(|| get_category_percentage(q, "gemini"))
                .unwrap_or(0);
            score += (max_pct as i64) * 100;
        }
    }

    // 3. LRU 破局机制：同配额下优先选择最久未使用的账号（上限 24 分）
    let last_used = account.last_used;
    let now = chrono::Utc::now().timestamp();
    let idle_hours = ((now - last_used).max(0) / 3600).min(24);
    score += idle_hours;

    score
}

/// 从所有账号中挑选当前最适合经典款切换的候选账号
pub fn find_best_candidate(
    current_id: &str,
    accounts: &[Account],
    threshold: i32,
    monitored_models: &[String],
) -> Option<Account> {
    let now = chrono::Utc::now().timestamp();
    accounts
        .iter()
        .filter(|acc| {
            acc.id != current_id
                && !acc.disabled
                && !acc.banned
                && !acc.is_validation_block_active(now)
                && !is_account_depleted(acc, threshold, monitored_models)
        })
        .max_by_key(|acc| calculate_candidate_score(acc, monitored_models))
        .cloned()
}

/// 检查并执行已启用客户端（经典款 / IDE / ACP / agy CLI）的配额耗尽自动切号
pub async fn check_and_auto_switch_all(
    proxy_state: &crate::commands::proxy::ProxyServiceState,
    app_handle: Option<&tauri::AppHandle>,
) -> Result<Vec<(String, String)>, String> {
    let _run_guard = AUTO_SWITCH_RUN_LOCK.lock().await;
    let runtime = RuntimeEnv::current();

    // 1. 配置检查
    let Ok(cfg) = runtime.load_app_config() else {
        return Ok(Vec::new());
    };

    let switch_config = if cfg.classic_auto_switch.enabled {
        cfg.classic_auto_switch
    } else if cfg.auto_switch_classic_depleted {
        // 兼容旧版单一布尔字段
        crate::models::config::ClassicAutoSwitchConfig {
            enabled: true,
            threshold_percentage: 0,
            monitored_models: vec![
                "gemini-3.8-flash".to_string(),
                "claude".to_string(),
                "gemini-3.1-pro-high".to_string(),
            ],
            targets: crate::models::config::default_classic_auto_switch_targets(),
        }
    } else {
        return Ok(Vec::new());
    };

    let threshold = switch_config.threshold_percentage as i32;
    let monitored_models = &switch_config.monitored_models;
    let targets = normalize_auto_switch_targets(&switch_config.targets);

    let classic_running = runtime.is_antigravity_running(None);
    let ide_running = runtime.is_antigravity_running(Some("ide"));
    let status = runtime.detect_active_clients_status()?;
    let accounts = runtime.list_accounts()?;

    let integration = match app_handle {
        Some(h) => crate::modules::integration::SystemManager::Desktop(h.clone()),
        None => crate::modules::integration::SystemManager::Headless,
    };

    let mut effective_classic_id = status.classic_account_id.clone();
    let mut effective_ide_id = status.ide_account_id.clone();
    let mut switched: Vec<(String, String)> = Vec::new();

    for target in targets {
        if is_target_cooldown_active(&target) {
            logger::log_info(&format!(
                "[AutoSwitch] Cooldown active for target '{}', skipping check.",
                target
            ));
            continue;
        }

        // 遵循 #3509：若 agy CLI 会话正在运行中，不强切以避免打断会话或被运行中的 CLI 回写旧凭据
        if target == "agy" && runtime.is_process_running_by_name("agy") {
            logger::log_info(
                "[AutoSwitch] Skipping 'agy' auto-switch while an active agy CLI session is running.",
            );
            continue;
        }

        let Some(current_id) =
            active_account_id_for_target(&target, &status, classic_running, ide_running)
        else {
            continue;
        };

        let current_acc = accounts.iter().find(|a| a.id == current_id);
        let is_depleted = match current_acc {
            Some(acc) => is_account_depleted(acc, threshold, monitored_models),
            None => true, // 当前绑定的账号在本地索引不存在，视为异常需切号
        };

        if !is_depleted {
            continue;
        }

        let current_email = current_acc
            .map(|a| a.email.clone())
            .unwrap_or_else(|| current_id.clone());
        logger::log_warn(&format!(
            "[AutoSwitch] Target '{}' account {} fell below threshold (<= {}%). Searching for replacement...",
            target, current_email, threshold
        ));

        let mut running_desktop_ids = Vec::new();
        if classic_running {
            if let Some(ref id) = effective_classic_id {
                running_desktop_ids.push(id.as_str());
            }
        }
        if ide_running {
            if let Some(ref id) = effective_ide_id {
                running_desktop_ids.push(id.as_str());
            }
        }

        let Some(candidate) = select_candidate_for_target(
            &target,
            &current_id,
            &accounts,
            threshold,
            monitored_models,
            &running_desktop_ids,
        ) else {
            logger::log_warn(&format!(
                "[AutoSwitch] All available accounts in pool are depleted for target '{}'! Circuit breaker engaged.",
                target
            ));
            continue;
        };

        logger::log_info(&format!(
            "[AutoSwitch] Auto-switching target '{}' from {} to candidate {} (ID: {})",
            target, current_email, candidate.email, candidate.id
        ));

        match runtime
            .switch_account(&candidate.id, Some(target.as_str()), &integration)
            .await
        {
            Ok(()) => {
                record_target_switch_now(&target);
                if target == "classic" {
                    effective_classic_id = Some(candidate.id.clone());
                } else if target == "ide" {
                    effective_ide_id = Some(candidate.id.clone());
                }

                if app_handle.is_some() {
                    let display = target_display_name(&target);
                    let msg = format!(
                        "{}当前账号配额低于预设阈值 ({}%)，已自动为您切换至 {}",
                        display, threshold, candidate.email
                    );
                    integration
                        .show_notification(&format!("Antigravity {}自动切换", display), &msg);
                }

                switched.push((target, candidate.email));
            }
            Err(e) => {
                logger::log_error(&format!(
                    "[AutoSwitch] Failed to switch target '{}' from {} to {}: {}",
                    target, current_email, candidate.email, e
                ));
            }
        }
    }

    if !switched.is_empty() {
        // 同步反代（如果已启动，同时涵盖 instance 与 admin_server）
        for tm in proxy_state.active_token_managers().await {
            let _ = tm.reload_all_accounts().await;
        }

        if let Some(handle) = app_handle {
            use tauri::Emitter;
            let _ = handle.emit("accounts://switched", ());
            let _ = crate::modules::tray::update_tray_menus(handle);
        }
    }

    Ok(switched)
}

/// 检查并执行经典款（及兼容调用方）配额耗尽自动热切换
pub async fn check_and_auto_switch_classic(
    proxy_state: &crate::commands::proxy::ProxyServiceState,
    app_handle: Option<&tauri::AppHandle>,
) -> Result<Option<String>, String> {
    let switched = check_and_auto_switch_all(proxy_state, app_handle).await?;
    Ok(switched
        .iter()
        .find(|(t, _)| t == "classic")
        .or_else(|| switched.first())
        .map(|(_, email)| email.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::quota::{ModelQuota, QuotaBucket, QuotaData, QuotaGroup};
    use crate::models::{Account, TokenData};

    fn make_test_account(
        id: &str,
        email: &str,
        flash_pct: i32,
        claude_pct: i32,
        tier: Option<&str>,
    ) -> Account {
        let mut q = QuotaData::new();
        q.subscription_tier = tier.map(String::from);
        q.models.push(ModelQuota {
            name: "gemini-3.8-flash".to_string(),
            percentage: flash_pct,
            reset_time: "".to_string(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        });
        q.models.push(ModelQuota {
            name: "claude-sonnet-4-6".to_string(),
            percentage: claude_pct,
            reset_time: "".to_string(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        });

        let mut acc = Account::new(
            id.to_string(),
            email.to_string(),
            TokenData::new(
                "test_access".to_string(),
                "test_refresh".to_string(),
                3600,
                Some(email.to_string()),
                None,
                None,
                false,
                None,
            ),
        );
        acc.quota = Some(q);
        acc.last_used = 1000;
        acc
    }

    #[test]
    fn test_is_account_depleted_with_custom_threshold() {
        let acc = make_test_account("acc1", "a1@test.com", 15, 80, None);
        let monitored = vec!["gemini-3.8-flash".to_string()];

        // 阈值 20%: 15% <= 20% -> 判定为耗尽
        assert!(is_account_depleted(&acc, 20, &monitored));

        // 阈值 10%: 15% > 10% -> 未耗尽
        assert!(!is_account_depleted(&acc, 10, &monitored));
    }

    #[test]
    fn test_is_account_depleted_specific_model_trigger() {
        let acc = make_test_account("acc1", "a1@test.com", 90, 5, None);

        // 如果用户只监控 claude，5% <= 10% -> 触发耗尽
        let monitored_claude = vec!["claude".to_string()];
        assert!(is_account_depleted(&acc, 10, &monitored_claude));

        // 如果用户只监控 flash，90% > 10% -> 不触发
        let monitored_flash = vec!["gemini-3.8-flash".to_string()];
        assert!(!is_account_depleted(&acc, 10, &monitored_flash));
    }

    #[test]
    fn test_is_account_depleted_model_forbidden_only_when_all_monitored_models_frozen() {
        let mut acc = make_test_account("acc1", "a1@test.com", 90, 90, None);
        acc.forbidden_models.insert("gemini-3.8-flash".to_string());

        // 只监控被冻结的 Gemini 模型 -> 耗尽
        assert!(is_account_depleted(
            &acc,
            10,
            &["gemini-3.8-flash".to_string()]
        ));
        // 监控未被冻结的 Claude -> 不判死
        assert!(!is_account_depleted(&acc, 10, &["claude".to_string()]));
        // 同时监控两者：并非全部冻结 -> 不整号判死
        assert!(!is_account_depleted(
            &acc,
            10,
            &["gemini-3.8-flash".to_string(), "claude".to_string()]
        ));
    }

    #[test]
    fn test_find_best_candidate_satisfies_threshold() {
        let current = make_test_account("current", "cur@test.com", 5, 5, None);
        // candidate 1 has low claude (8%), so with threshold 10% it's depleted for claude
        let cand1 = make_test_account("cand1", "c1@test.com", 80, 8, Some("PRO"));
        // candidate 2 has both high (60%, 70%)
        let cand2 = make_test_account("cand2", "c2@test.com", 60, 70, Some("FREE"));

        let monitored = vec!["claude".to_string()];
        let accounts = vec![current, cand1, cand2.clone()];

        let best = find_best_candidate("current", &accounts, 10, &monitored);
        assert!(best.is_some());
        assert_eq!(best.unwrap().id, "cand2");
    }

    #[test]
    fn test_calculate_candidate_score_tier_hierarchy() {
        let monitored = vec!["claude".to_string()];
        let ultra = make_test_account("u", "u@test.com", 50, 50, Some("ULTRA"));
        let pro = make_test_account("p", "p@test.com", 50, 50, Some("PRO"));
        let enterprise = make_test_account("e", "e@test.com", 50, 50, Some("ENTERPRISE"));
        let plus = make_test_account("pl", "pl@test.com", 50, 50, Some("PLUS"));
        let free = make_test_account("f", "f@test.com", 50, 50, Some("FREE"));

        let s_ultra = calculate_candidate_score(&ultra, &monitored);
        let s_pro = calculate_candidate_score(&pro, &monitored);
        let s_ent = calculate_candidate_score(&enterprise, &monitored);
        let s_plus = calculate_candidate_score(&plus, &monitored);
        let s_free = calculate_candidate_score(&free, &monitored);

        assert!(s_ultra > s_pro);
        assert_eq!(s_pro, s_ent);
        assert!(s_pro > s_plus);
        assert!(s_plus > s_free);
    }

    #[test]
    fn test_is_account_depleted_category_gemini_and_claude() {
        let acc = make_test_account("acc1", "a1@test.com", 8, 90, None);

        // 监控 gemini (此时 flash 为 8%)，阈值 10% -> 触发耗尽
        assert!(is_account_depleted(&acc, 10, &["gemini".to_string()]));

        // 监控 claude (此时 claude 为 90%)，阈值 10% -> 未耗尽
        assert!(!is_account_depleted(&acc, 10, &["claude".to_string()]));

        // 两者都监控，任一低于阈值即触发 -> 触发耗尽
        assert!(is_account_depleted(
            &acc,
            10,
            &["gemini".to_string(), "claude".to_string()]
        ));
    }

    #[test]
    fn test_is_account_depleted_with_empty_models_quota_groups_fallback() {
        // 当 q.models 为空时，通过 q.quota_groups 回退判定
        let mut q = QuotaData::new();
        q.quota_groups = Some(vec![QuotaGroup {
            display_name: "Gemini Models".to_string(),
            description: None,
            buckets: vec![
                QuotaBucket {
                    bucket_id: "gemini-5h".to_string(),
                    window: "5h".to_string(),
                    remaining_fraction: 0.05, // 5% <= 10% 耗尽阈值
                    reset_time: "".to_string(),
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                },
                QuotaBucket {
                    bucket_id: "gemini-weekly".to_string(),
                    window: "weekly".to_string(),
                    remaining_fraction: 0.80,
                    reset_time: "".to_string(),
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                },
            ],
        }]);

        let mut acc = Account::new(
            "acc_empty_models".to_string(),
            "empty@test.com".to_string(),
            TokenData::new(
                "test_access".to_string(),
                "test_refresh".to_string(),
                3600,
                Some("empty@test.com".to_string()),
                None,
                None,
                false,
                None,
            ),
        );
        acc.quota = Some(q);

        // 默认监控空列表时使用 gemini 类别，5% <= 10% -> 耗尽
        assert!(is_account_depleted(&acc, 10, &[]));

        // 监控 gemini，5% <= 10% -> 耗尽
        assert!(is_account_depleted(&acc, 10, &["gemini".to_string()]));

        // 阈值降至 3% 时，5% > 3% -> 未耗尽
        assert!(!is_account_depleted(&acc, 3, &["gemini".to_string()]));
    }

    #[test]
    fn test_find_model_percentage_isolates_dedicated_g4_argon_and_matches_3p_bucket_id() {
        let now = chrono::Utc::now().timestamp();
        let future_reset = chrono::DateTime::from_timestamp(now + 7200, 0)
            .unwrap()
            .to_rfc3339();
        let mut q = QuotaData::new();
        q.models = vec![
            crate::models::quota::ModelQuota {
                name: "gemini-4-neon".to_string(),
                percentage: 85,
                reset_time: future_reset.clone(),
                display_name: None,
                supports_images: None,
                supports_thinking: None,
                thinking_budget: None,
                recommended: None,
                max_tokens: None,
                max_output_tokens: None,
                model: None,
                supported_mime_types: None,
            },
            crate::models::quota::ModelQuota {
                name: "claude-opus-5-5-high".to_string(),
                percentage: 70,
                reset_time: future_reset.clone(),
                display_name: None,
                supports_images: None,
                supports_thinking: None,
                thinking_budget: None,
                recommended: None,
                max_tokens: None,
                max_output_tokens: None,
                model: None,
                supported_mime_types: None,
            },
        ];
        q.quota_groups = Some(vec![
            QuotaGroup {
                display_name: "Gemini Models".to_string(),
                description: None,
                buckets: vec![QuotaBucket {
                    bucket_id: "gemini-weekly".to_string(),
                    window: "weekly".to_string(),
                    remaining_fraction: 0.85,
                    reset_time: future_reset.clone(),
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                }],
            },
            QuotaGroup {
                display_name: "Gemini 4 Argon".to_string(),
                description: None,
                buckets: vec![QuotaBucket {
                    bucket_id: "gemini-argon-wtu-weekly".to_string(),
                    window: "weekly".to_string(),
                    remaining_fraction: 0.0,
                    reset_time: future_reset.clone(),
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                }],
            },
            QuotaGroup {
                display_name: "Third Party Pool".to_string(),
                description: None,
                buckets: vec![QuotaBucket {
                    bucket_id: "3p-weekly".to_string(),
                    window: "weekly".to_string(),
                    remaining_fraction: 0.0,
                    reset_time: future_reset,
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                }],
            },
        ]);

        // Zeroed Argon group must NOT zero out gemini-4-neon
        assert_eq!(find_model_percentage(&q, "gemini-4-neon"), Some(85));
        // Exhausted 3p-weekly bucket (matched via bucket_id even without "claude" in display_name) MUST zero out claude
        assert_eq!(find_model_percentage(&q, "claude-opus-5-5-high"), Some(0));
    }

    fn make_dual_bucket_quota(weekly: f64, five_hour: f64) -> QuotaData {
        let now = chrono::Utc::now().timestamp();
        let future_reset = chrono::DateTime::from_timestamp(now + 7200, 0)
            .unwrap()
            .to_rfc3339();
        let mut q = QuotaData::new();
        q.subscription_tier = Some("PRO".to_string());
        q.quota_groups = Some(vec![QuotaGroup {
            display_name: "Gemini Models".to_string(),
            description: None,
            buckets: vec![
                QuotaBucket {
                    bucket_id: "gemini-weekly".to_string(),
                    window: "weekly".to_string(),
                    remaining_fraction: weekly,
                    reset_time: future_reset.clone(),
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                },
                QuotaBucket {
                    bucket_id: "gemini-5h".to_string(),
                    window: "5h".to_string(),
                    remaining_fraction: five_hour,
                    reset_time: future_reset,
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                },
            ],
        }]);
        q
    }

    #[test]
    fn test_get_category_percentage_uses_min_of_weekly_and_5h_with_floor() {
        assert_eq!(
            get_category_percentage(&make_dual_bucket_quota(0.1918, 1.0), "gemini"),
            Some(19)
        );
        assert_eq!(
            get_category_percentage(&make_dual_bucket_quota(0.7107, 1.0), "gemini"),
            Some(71)
        );
        assert_eq!(
            get_category_percentage(&make_dual_bucket_quota(0.7941, 0.2563), "gemini"),
            Some(25)
        );
        assert_eq!(
            get_category_percentage(&make_dual_bucket_quota(0.80, 0.006), "gemini"),
            Some(0)
        );
        assert_eq!(
            get_category_percentage(&make_dual_bucket_quota(0.05, 1.0), "gemini"),
            Some(0)
        );
    }

    #[test]
    fn test_calculate_candidate_score_quota_outranks_stale_lru() {
        let now = chrono::Utc::now().timestamp();
        let monitored = vec!["gemini".to_string()];

        let mut high_recent = make_test_account("high", "high@test.com", 71, 100, Some("PRO"));
        high_recent.quota = Some(make_dual_bucket_quota(0.7107, 1.0));
        high_recent.last_used = now - 3600;

        let mut low_stale = make_test_account("low", "low@test.com", 19, 100, Some("PRO"));
        low_stale.quota = Some(make_dual_bucket_quota(0.1918, 1.0));
        low_stale.last_used = now - 100 * 3600;

        assert!(
            calculate_candidate_score(&high_recent, &monitored)
                > calculate_candidate_score(&low_stale, &monitored)
        );
    }

    #[test]
    fn test_normalize_auto_switch_targets_defaults_and_aliases() {
        assert_eq!(
            normalize_auto_switch_targets(&[]),
            vec!["classic".to_string()]
        );
        assert_eq!(
            normalize_auto_switch_targets(&[
                "cli".to_string(),
                "plugin".to_string(),
                "IDE".to_string(),
                "agy".to_string()
            ]),
            vec!["ide".to_string(), "acp".to_string(), "agy".to_string()]
        );
    }

    #[test]
    fn test_select_candidate_aligns_agy_with_healthy_running_desktop_account() {
        let forbidden_agy = make_test_account("agy_cur", "agy@test.com", 0, 0, Some("PRO"));
        let desktop_cur = make_test_account("desk_cur", "desk@test.com", 40, 100, Some("PRO"));
        let higher_pool = make_test_account("pool_hi", "pool@test.com", 90, 100, Some("PRO"));
        let accounts = vec![forbidden_agy, desktop_cur, higher_pool];
        let monitored = vec!["gemini".to_string()];

        // Even though pool_hi has higher quota (90% > 40%), agy aligns with running desktop account
        // to avoid overwriting the shared system keyring under the running desktop client.
        let picked =
            select_candidate_for_target("agy", "agy_cur", &accounts, 10, &monitored, &["desk_cur"])
                .unwrap();
        assert_eq!(picked.id, "desk_cur");

        // When no desktop client is running, agy picks the highest-quota pool candidate.
        let picked_no_desktop =
            select_candidate_for_target("agy", "agy_cur", &accounts, 10, &monitored, &[]).unwrap();
        assert_eq!(picked_no_desktop.id, "pool_hi");
    }

    static TEST_SCHEDULER_LOCK: Lazy<tokio::sync::Mutex<()>> =
        Lazy::new(|| tokio::sync::Mutex::new(()));

    struct MockSchedulerEnv {
        config: Mutex<crate::models::AppConfig>,
        classic_running: std::sync::atomic::AtomicBool,
        ide_running: std::sync::atomic::AtomicBool,
        agy_running: std::sync::atomic::AtomicBool,
        status: Mutex<ActiveClientsStatus>,
        accounts: Mutex<Vec<Account>>,
        fail_first_acp: std::sync::atomic::AtomicBool,
        recorded_switches: Mutex<Vec<(String, String)>>,
        config_loads: std::sync::atomic::AtomicUsize,
        in_flight: std::sync::atomic::AtomicUsize,
        max_in_flight: std::sync::atomic::AtomicUsize,
        entered_notify: Option<std::sync::Arc<tokio::sync::Notify>>,
        release_notify: Option<std::sync::Arc<tokio::sync::Notify>>,
    }

    impl MockSchedulerEnv {
        fn new(
            config: crate::models::AppConfig,
            classic_running: bool,
            ide_running: bool,
            agy_running: bool,
            status: ActiveClientsStatus,
            accounts: Vec<Account>,
        ) -> Self {
            Self {
                config: Mutex::new(config),
                classic_running: std::sync::atomic::AtomicBool::new(classic_running),
                ide_running: std::sync::atomic::AtomicBool::new(ide_running),
                agy_running: std::sync::atomic::AtomicBool::new(agy_running),
                status: Mutex::new(status),
                accounts: Mutex::new(accounts),
                fail_first_acp: std::sync::atomic::AtomicBool::new(false),
                recorded_switches: Mutex::new(Vec::new()),
                config_loads: std::sync::atomic::AtomicUsize::new(0),
                in_flight: std::sync::atomic::AtomicUsize::new(0),
                max_in_flight: std::sync::atomic::AtomicUsize::new(0),
                entered_notify: None,
                release_notify: None,
            }
        }
    }

    impl AutoSwitchTestSeam for MockSchedulerEnv {
        fn load_app_config(&self) -> Result<crate::models::AppConfig, String> {
            self.config_loads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.config.lock().unwrap().clone())
        }

        fn is_antigravity_running(&self, client: Option<&str>) -> bool {
            match client {
                Some("ide") => self.ide_running.load(std::sync::atomic::Ordering::SeqCst),
                _ => self
                    .classic_running
                    .load(std::sync::atomic::Ordering::SeqCst),
            }
        }

        fn is_process_running_by_name(&self, name: &str) -> bool {
            name == "agy" && self.agy_running.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String> {
            Ok(self.status.lock().unwrap().clone())
        }

        fn list_accounts(&self) -> Result<Vec<Account>, String> {
            Ok(self.accounts.lock().unwrap().clone())
        }

        fn switch_account<'a>(
            &'a self,
            account_id: &'a str,
            target: Option<&'a str>,
        ) -> BoxFuture<'a, Result<(), String>> {
            let target_name = target.unwrap_or("classic").to_string();
            let account_id_owned = account_id.to_string();
            Box::pin(async move {
                let current = self
                    .in_flight
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                    + 1;
                let mut prev_max = self.max_in_flight.load(std::sync::atomic::Ordering::SeqCst);
                while current > prev_max {
                    match self.max_in_flight.compare_exchange(
                        prev_max,
                        current,
                        std::sync::atomic::Ordering::SeqCst,
                        std::sync::atomic::Ordering::SeqCst,
                    ) {
                        Ok(_) => break,
                        Err(actual) => prev_max = actual,
                    }
                }

                if let Some(ref entered) = self.entered_notify {
                    entered.notify_one();
                }
                if let Some(ref release) = self.release_notify {
                    release.notified().await;
                }

                self.recorded_switches
                    .lock()
                    .unwrap()
                    .push((target_name.clone(), account_id_owned));
                self.in_flight
                    .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);

                if target_name == "acp"
                    && self
                        .fail_first_acp
                        .swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    return Err("simulated acp failure".to_string());
                }
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn test_check_and_auto_switch_all_dispatches_enabled_targets_aligns_agy_and_enforces_cooldown(
    ) {
        let _scheduler_guard = TEST_SCHEDULER_LOCK.lock().await;
        let mut cfg = crate::models::AppConfig::new();
        cfg.classic_auto_switch.enabled = true;
        cfg.classic_auto_switch.threshold_percentage = 10;
        cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        cfg.classic_auto_switch.targets = vec![
            "classic".to_string(),
            "ide".to_string(),
            "acp".to_string(),
            "agy".to_string(),
        ];

        let status = ActiveClientsStatus {
            classic_account_id: Some("classic_cur".to_string()),
            classic_email: Some("classic@test.com".to_string()),
            ide_account_id: Some("ide_cur".to_string()),
            ide_email: Some("ide@test.com".to_string()),
            agy_account_id: Some("agy_cur".to_string()),
            agy_email: Some("agy@test.com".to_string()),
            acp_account_id: Some("acp_cur".to_string()),
            acp_email: Some("acp@test.com".to_string()),
        };

        let accounts = vec![
            make_test_account("classic_cur", "classic@test.com", 5, 100, Some("PRO")),
            make_test_account("ide_cur", "ide@test.com", 5, 100, Some("PRO")),
            make_test_account("acp_cur", "acp@test.com", 5, 100, Some("PRO")),
            make_test_account("agy_cur", "agy@test.com", 0, 100, Some("PRO")),
            make_test_account("cand_best", "best@test.com", 85, 100, Some("PRO")),
            make_test_account("cand_second", "second@test.com", 70, 100, Some("PRO")),
        ];

        let mock = std::sync::Arc::new(MockSchedulerEnv::new(
            cfg, true, false, false, status, accounts,
        ));
        mock.fail_first_acp
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _seam_guard = install_test_seam(mock.clone());
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        // Run 1: ide is skipped (not running), classic switches, acp error is isolated without
        // blocking agy, and agy switches/aligns to cand_best.
        let switched_1 = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("check_and_auto_switch_all run 1 timed out")
        .unwrap();

        assert_eq!(
            switched_1,
            vec![
                ("classic".to_string(), "best@test.com".to_string()),
                ("agy".to_string(), "best@test.com".to_string()),
            ]
        );
        assert_eq!(
            *mock.recorded_switches.lock().unwrap(),
            vec![
                ("classic".to_string(), "cand_best".to_string()),
                ("acp".to_string(), "cand_best".to_string()),
                ("agy".to_string(), "cand_best".to_string()),
            ]
        );

        // Run 2 immediately: classic and agy are guarded by 60s cooldown; failed acp retries cleanly.
        let switched_2 = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("check_and_auto_switch_all run 2 timed out")
        .unwrap();

        assert_eq!(
            switched_2,
            vec![("acp".to_string(), "best@test.com".to_string())]
        );
        assert_eq!(
            *mock.recorded_switches.lock().unwrap(),
            vec![
                ("classic".to_string(), "cand_best".to_string()),
                ("acp".to_string(), "cand_best".to_string()),
                ("agy".to_string(), "cand_best".to_string()),
                ("acp".to_string(), "cand_best".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn test_check_and_auto_switch_all_running_ide_and_running_agy_guard() {
        let _scheduler_guard = TEST_SCHEDULER_LOCK.lock().await;
        let mut cfg = crate::models::AppConfig::new();
        cfg.classic_auto_switch.enabled = true;
        cfg.classic_auto_switch.threshold_percentage = 10;
        cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        cfg.classic_auto_switch.targets = vec!["ide".to_string(), "agy".to_string()];

        let status = ActiveClientsStatus {
            classic_account_id: None,
            classic_email: None,
            ide_account_id: Some("ide_cur".to_string()),
            ide_email: Some("ide@test.com".to_string()),
            agy_account_id: Some("agy_cur".to_string()),
            agy_email: Some("agy@test.com".to_string()),
            acp_account_id: None,
            acp_email: None,
        };

        let accounts = vec![
            make_test_account("ide_cur", "ide@test.com", 0, 100, Some("PRO")),
            make_test_account("agy_cur", "agy@test.com", 0, 100, Some("PRO")),
            make_test_account("cand_best", "best@test.com", 80, 100, Some("PRO")),
        ];

        let mock = std::sync::Arc::new(MockSchedulerEnv::new(
            cfg, false, true, true, status, accounts,
        ));
        let _seam_guard = install_test_seam(mock.clone());
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        // Run 1: running IDE switches; running agy CLI session is skipped (#3509).
        let switched_1 = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("check_and_auto_switch_all run 1 timed out")
        .unwrap();

        assert_eq!(
            switched_1,
            vec![("ide".to_string(), "best@test.com".to_string())]
        );
        assert_eq!(
            *mock.recorded_switches.lock().unwrap(),
            vec![("ide".to_string(), "cand_best".to_string())]
        );

        // Run 2: agy CLI is now idle and higher-quota pool candidate exists, yet agy aligns to the
        // healthy running IDE account (cand_best, 80%) instead of overwriting shared keyring with cand_higher (95%).
        mock.agy_running
            .store(false, std::sync::atomic::Ordering::SeqCst);
        mock.status.lock().unwrap().ide_account_id = Some("cand_best".to_string());
        mock.accounts.lock().unwrap().push(make_test_account(
            "cand_higher",
            "higher@test.com",
            95,
            100,
            Some("PRO"),
        ));

        let switched_2 = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("check_and_auto_switch_all run 2 timed out")
        .unwrap();

        assert_eq!(
            switched_2,
            vec![("agy".to_string(), "best@test.com".to_string())]
        );
        assert_eq!(
            *mock.recorded_switches.lock().unwrap(),
            vec![
                ("ide".to_string(), "cand_best".to_string()),
                ("agy".to_string(), "cand_best".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn test_check_and_auto_switch_all_serializes_concurrent_invocations() {
        let _scheduler_guard = TEST_SCHEDULER_LOCK.lock().await;
        let mut cfg = crate::models::AppConfig::new();
        cfg.classic_auto_switch.enabled = true;
        cfg.classic_auto_switch.threshold_percentage = 10;
        cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        cfg.classic_auto_switch.targets = vec!["classic".to_string()];

        let status = ActiveClientsStatus {
            classic_account_id: Some("classic_cur".to_string()),
            classic_email: Some("classic@test.com".to_string()),
            ide_account_id: None,
            ide_email: None,
            agy_account_id: None,
            agy_email: None,
            acp_account_id: None,
            acp_email: None,
        };

        let accounts = vec![
            make_test_account("classic_cur", "classic@test.com", 0, 100, Some("PRO")),
            make_test_account("cand_best", "best@test.com", 80, 100, Some("PRO")),
        ];

        let entered = std::sync::Arc::new(tokio::sync::Notify::new());
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        let mut mock_env = MockSchedulerEnv::new(cfg, true, false, false, status, accounts);
        mock_env.entered_notify = Some(entered.clone());
        mock_env.release_notify = Some(release.clone());

        let mock = std::sync::Arc::new(mock_env);
        let _seam_guard = install_test_seam(mock.clone());
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        let p1 = proxy_state.clone();
        let h1 = tokio::spawn(async move { check_and_auto_switch_all(&p1, None).await });

        tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
            .await
            .expect("task 1 did not enter switch_account in time");

        let p2 = proxy_state.clone();
        let h2 = tokio::spawn(async move { check_and_auto_switch_all(&p2, None).await });

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            mock.config_loads.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(mock.in_flight.load(std::sync::atomic::Ordering::SeqCst), 1);

        release.notify_one();

        let r1 = tokio::time::timeout(std::time::Duration::from_secs(5), h1)
            .await
            .expect("task 1 timed out")
            .unwrap()
            .unwrap();
        let r2 = tokio::time::timeout(std::time::Duration::from_secs(5), h2)
            .await
            .expect("task 2 timed out")
            .unwrap()
            .unwrap();

        assert_eq!(
            mock.max_in_flight.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(
            mock.config_loads.load(std::sync::atomic::Ordering::SeqCst),
            2
        );
        assert_eq!(
            r1,
            vec![("classic".to_string(), "best@test.com".to_string())]
        );
        assert!(r2.is_empty());
        assert_eq!(mock.recorded_switches.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn test_check_and_auto_switch_all_legacy_bool_fallback_defaults_to_classic_only() {
        let _scheduler_guard = TEST_SCHEDULER_LOCK.lock().await;
        let mut cfg = crate::models::AppConfig::new();
        cfg.classic_auto_switch.enabled = false;
        cfg.auto_switch_classic_depleted = true;
        cfg.classic_auto_switch.targets =
            vec!["classic".to_string(), "acp".to_string(), "agy".to_string()];

        let status = ActiveClientsStatus {
            classic_account_id: Some("classic_cur".to_string()),
            classic_email: Some("classic@test.com".to_string()),
            ide_account_id: None,
            ide_email: None,
            agy_account_id: Some("agy_cur".to_string()),
            agy_email: Some("agy@test.com".to_string()),
            acp_account_id: Some("acp_cur".to_string()),
            acp_email: Some("acp@test.com".to_string()),
        };

        let accounts = vec![
            make_test_account("classic_cur", "classic@test.com", 0, 0, Some("PRO")),
            make_test_account("acp_cur", "acp@test.com", 0, 0, Some("PRO")),
            make_test_account("agy_cur", "agy@test.com", 0, 0, Some("PRO")),
            make_test_account("cand_best", "best@test.com", 90, 90, Some("PRO")),
        ];

        let mock = std::sync::Arc::new(MockSchedulerEnv::new(
            cfg, true, false, false, status, accounts,
        ));
        let _seam_guard = install_test_seam(mock.clone());
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        let switched = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("check_and_auto_switch_all legacy timed out")
        .unwrap();

        assert_eq!(
            switched,
            vec![("classic".to_string(), "best@test.com".to_string())]
        );
        assert_eq!(
            *mock.recorded_switches.lock().unwrap(),
            vec![("classic".to_string(), "cand_best".to_string())]
        );
    }
}
