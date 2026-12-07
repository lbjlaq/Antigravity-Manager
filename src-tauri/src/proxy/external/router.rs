use crate::proxy::external::bridge::supports_protocol_bridge;
use crate::proxy::external::config::{
    ExternalApiConfig, ExternalApiKey, ExternalModelEntry, ExternalProtocol, ExternalProvider,
    ModelPriorityRule,
};
use dashmap::DashMap;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

#[derive(Debug, Clone)]
pub struct ExternalCandidate {
    pub provider: ExternalProvider,
    pub model_entry: ExternalModelEntry,
    pub requested_model: String,
    pub upstream_model: String,
    pub effective_priority: i32,
}

#[derive(Debug, Clone)]
pub struct RoutePlan {
    pub pre_native: Vec<ExternalCandidate>,
    pub allow_native: bool,
    pub post_native: Vec<ExternalCandidate>,
    pub fallback_on_error: bool,
}

impl RoutePlan {
    pub fn native_only() -> Self {
        Self {
            pre_native: Vec::new(),
            allow_native: true,
            post_native: Vec::new(),
            fallback_on_error: true,
        }
    }

    pub fn is_native_only(&self) -> bool {
        self.pre_native.is_empty() && self.post_native.is_empty() && self.allow_native
    }
}

#[derive(Debug, Clone)]
pub struct ExternalExposedModel {
    pub id: String,
    pub provider_id: String,
    pub provider_name: String,
    pub protocol: ExternalProtocol,
    pub max_output_tokens: Option<u32>,
}

pub struct ExternalRouter {
    config: RwLock<ExternalApiConfig>,
    key_cooldowns: DashMap<String, Instant>,
    provider_cooldowns: DashMap<String, Instant>,
    rr_cursor: AtomicUsize,
}

impl ExternalRouter {
    pub fn new(initial: ExternalApiConfig) -> Self {
        Self {
            config: RwLock::new(initial),
            key_cooldowns: DashMap::new(),
            provider_cooldowns: DashMap::new(),
            rr_cursor: AtomicUsize::new(0),
        }
    }

    pub async fn get_config(&self) -> ExternalApiConfig {
        self.config.read().await.clone()
    }

    pub async fn get_effective_config(&self) -> ExternalApiConfig {
        self.config.read().await.effective()
    }

    pub async fn update_config(&self, new_config: ExternalApiConfig) {
        let mut guard = self.config.write().await;
        *guard = new_config;
    }

    pub async fn is_enabled(&self) -> bool {
        self.config.read().await.effective().enabled
    }

    /// 联合 custom_mapping 规划路由：优先按原始模型名匹配外部渠道，未命中时再按映射后目标模型名查找外部渠道
    pub async fn plan_route_with_mapping(
        &self,
        model: &str,
        protocol: ExternalProtocol,
        custom_mapping: &HashMap<String, String>,
    ) -> RoutePlan {
        let initial = self.plan_route(model, protocol).await;
        if !initial.pre_native.is_empty() || !initial.post_native.is_empty() {
            return initial;
        }
        if custom_mapping.is_empty() {
            return initial;
        }
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return initial;
        }

        let Some(mapped) = crate::proxy::common::model_mapping::resolve_custom_model_route(
            trimmed,
            custom_mapping,
        ) else {
            return initial;
        };
        let mapped_trimmed = mapped.trim();
        if mapped_trimmed.is_empty() || mapped_trimmed.eq_ignore_ascii_case(trimmed) {
            return initial;
        }

        let mut mapped_plan = self.plan_route(mapped_trimmed, protocol).await;
        if mapped_plan.pre_native.is_empty() && mapped_plan.post_native.is_empty() {
            return initial;
        }

        for cand in &mut mapped_plan.pre_native {
            cand.requested_model = trimmed.to_string();
        }
        for cand in &mut mapped_plan.post_native {
            cand.requested_model = trimmed.to_string();
        }
        mapped_plan
    }

    /// 规划某次请求的路由顺序（外部高优 -> 原生账号池 -> 外部降级），支持跨协议桥接渠道
    pub async fn plan_route(&self, model: &str, protocol: ExternalProtocol) -> RoutePlan {
        let cfg = self.config.read().await.effective();
        if !cfg.enabled {
            return RoutePlan::native_only();
        }

        let trimmed_model = model.trim();
        if trimmed_model.is_empty() {
            return RoutePlan::native_only();
        }

        // 1. 查找匹配此模型的优先级规则（精确匹配优先，其次最具体通配符）
        let matched_rule = find_best_priority_rule(&cfg.model_priorities, trimmed_model);

        // 2. 计算原生账号池是否允许及优先级
        let (allow_native, native_priority, fallback_on_error) = match matched_rule {
            Some(rule) => {
                let native_target = rule
                    .targets
                    .iter()
                    .find(|t| t.target.eq_ignore_ascii_case("native"));
                match native_target {
                    Some(t) => (t.enabled, t.priority, rule.fallback_on_error),
                    // 规则显式存在但未包含 native 时，默认视为不走 native（若没有任何外部匹配则下方兜底检查）
                    None => (false, i32::MIN, rule.fallback_on_error),
                }
            }
            None => (
                true,
                cfg.default_native_priority,
                cfg.default_fallback_on_error,
            ),
        };

        // 3. 收集所有同协议或可跨协议桥接且匹配模型名的外部渠道候选
        let mut candidates = Vec::new();
        for provider in &cfg.providers {
            if !provider.enabled || !supports_protocol_bridge(protocol, provider.protocol) {
                continue;
            }
            if !provider.has_usable_credentials() {
                continue;
            }

            let Some((entry, upstream_model)) = match_provider_model(provider, trimmed_model)
            else {
                continue;
            };

            let target_key = format!("provider:{}", provider.id);
            let rule_target = matched_rule.and_then(|r| {
                r.targets
                    .iter()
                    .find(|t| t.target.eq_ignore_ascii_case(&target_key))
            });

            if let Some(rt) = rule_target {
                if !rt.enabled {
                    continue;
                }
            }

            let effective_priority = rule_target
                .map(|rt| rt.priority)
                .or(entry.priority_override)
                .unwrap_or(provider.priority);

            candidates.push(ExternalCandidate {
                provider: provider.clone(),
                model_entry: entry,
                requested_model: trimmed_model.to_string(),
                upstream_model,
                effective_priority,
            });
        }

        if candidates.is_empty() {
            return RoutePlan {
                pre_native: Vec::new(),
                allow_native,
                post_native: Vec::new(),
                fallback_on_error,
            };
        }

        // 4. 排序：优先级降序 -> 非冷却渠道优先 -> 同协议优先于跨协议，同桶内按 weight 加权轮询选取首位
        let cursor = self.rr_cursor.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        let mut sorted: Vec<ExternalCandidate> = Vec::with_capacity(candidates.len());
        let mut grouped: Vec<(i32, bool, bool, Vec<ExternalCandidate>)> = Vec::new();

        candidates.sort_by(|a, b| {
            let a_cool = self.is_provider_cooled(&a.provider, now);
            let b_cool = self.is_provider_cooled(&b.provider, now);
            let a_cross = a.provider.protocol != protocol;
            let b_cross = b.provider.protocol != protocol;
            b.effective_priority
                .cmp(&a.effective_priority)
                .then_with(|| a_cool.cmp(&b_cool))
                .then_with(|| a_cross.cmp(&b_cross))
        });

        for cand in candidates {
            let cooled = self.is_provider_cooled(&cand.provider, now);
            let cross = cand.provider.protocol != protocol;
            if let Some((p, c, cr, bucket)) = grouped.last_mut() {
                if *p == cand.effective_priority && *c == cooled && *cr == cross {
                    bucket.push(cand);
                    continue;
                }
            }
            grouped.push((cand.effective_priority, cooled, cross, vec![cand]));
        }

        for (_, _, _, mut bucket) in grouped {
            if bucket.len() > 1 {
                let total_weight: usize = bucket
                    .iter()
                    .map(|c| c.provider.weight.max(1) as usize)
                    .sum();
                let mut target = cursor % total_weight.max(1);
                let mut picked_idx = 0usize;
                for (idx, c) in bucket.iter().enumerate() {
                    let w = c.provider.weight.max(1) as usize;
                    if target < w {
                        picked_idx = idx;
                        break;
                    }
                    target -= w;
                }
                bucket.rotate_left(picked_idx);
            }
            sorted.extend(bucket);
        }

        let mut pre_native = Vec::new();
        let mut post_native = Vec::new();
        for cand in sorted {
            if !allow_native || cand.effective_priority > native_priority {
                pre_native.push(cand);
            } else {
                post_native.push(cand);
            }
        }

        RoutePlan {
            pre_native,
            allow_native,
            post_native,
            fallback_on_error,
        }
    }

    /// 收集所有启用外部渠道中需要对外暴露的模型清单（供 /v1/models 等聚合展示）
    pub async fn collect_exposed_models(&self) -> Vec<ExternalExposedModel> {
        let cfg = self.config.read().await.effective();
        if !cfg.enabled {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for provider in &cfg.providers {
            if !provider.enabled {
                continue;
            }
            if !provider.has_usable_credentials() {
                continue;
            }
            for entry in &provider.models {
                if !entry.enabled || !entry.expose_in_list {
                    continue;
                }
                let display_id = provider.display_model_name(entry);
                if display_id.is_empty() || display_id.contains('*') {
                    continue;
                }
                let lower = display_id.to_ascii_lowercase();
                if seen.insert(lower) {
                    out.push(ExternalExposedModel {
                        id: display_id,
                        provider_id: provider.id.clone(),
                        provider_name: provider.name.clone(),
                        protocol: provider.protocol,
                        max_output_tokens: entry.max_tokens_override,
                    });
                }
            }
        }
        out
    }

    /// 按模型 ID 查找外部已暴露模型（供 GET /v1/models/:model 使用）
    pub async fn find_exposed_model(&self, model: &str) -> Option<ExternalExposedModel> {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.collect_exposed_models()
            .await
            .into_iter()
            .find(|m| m.id.eq_ignore_ascii_case(trimmed))
    }

    /// 为指定渠道选择有序可用 Key 列表（未冷却 Key 轮询在前，冷却 Key 兜底在后）
    pub fn select_ordered_keys(&self, provider: &ExternalProvider) -> Vec<ExternalApiKey> {
        let enabled_keys: Vec<ExternalApiKey> = provider
            .api_keys
            .iter()
            .filter(|k| k.enabled && !k.key.trim().is_empty())
            .cloned()
            .collect();
        if enabled_keys.is_empty() {
            if provider.is_local_endpoint() {
                return vec![ExternalApiKey {
                    id: "local_nokey".to_string(),
                    key: String::new(),
                    label: Some("local".to_string()),
                    enabled: true,
                }];
            }
            return Vec::new();
        }

        let now = Instant::now();
        let mut fresh = Vec::new();
        let mut cooled: Vec<(Instant, ExternalApiKey)> = Vec::new();

        for key in enabled_keys {
            let cooldown_key = Self::key_cooldown_id(&provider.id, &key.id);
            if let Some(until) = self.key_cooldowns.get(&cooldown_key) {
                if *until > now {
                    cooled.push((*until, key));
                    continue;
                }
            }
            fresh.push(key);
        }

        if fresh.len() > 1 {
            let rot = self.rr_cursor.fetch_add(1, Ordering::Relaxed) % fresh.len();
            fresh.rotate_left(rot);
        }

        if !cooled.is_empty() {
            cooled.sort_by_key(|(until, _)| *until);
            fresh.extend(cooled.into_iter().map(|(_, k)| k));
        }

        fresh
    }

    pub fn mark_key_cooldown(&self, provider_id: &str, key_id: &str, secs: u64) {
        let id = Self::key_cooldown_id(provider_id, key_id);
        self.key_cooldowns
            .insert(id, Instant::now() + Duration::from_secs(secs));
    }

    pub fn mark_provider_cooldown(&self, provider_id: &str, secs: u64) {
        self.provider_cooldowns.insert(
            provider_id.to_string(),
            Instant::now() + Duration::from_secs(secs),
        );
    }

    pub fn clear_cooldowns(&self, provider_id: &str) {
        self.provider_cooldowns.remove(provider_id);
        let prefix = format!("{}:", provider_id);
        self.key_cooldowns.retain(|k, _| !k.starts_with(&prefix));
    }

    fn key_cooldown_id(provider_id: &str, key_id: &str) -> String {
        format!("{}:{}", provider_id, key_id)
    }

    fn is_provider_cooled(&self, provider: &ExternalProvider, now: Instant) -> bool {
        if let Some(until) = self.provider_cooldowns.get(&provider.id) {
            if *until > now {
                return true;
            }
        }
        // 所有启用 Key 都在冷却中也视为渠道冷却
        let enabled: Vec<&ExternalApiKey> = provider
            .api_keys
            .iter()
            .filter(|k| k.enabled && !k.key.trim().is_empty())
            .collect();
        if enabled.is_empty() {
            return !provider.is_local_endpoint();
        }
        enabled.iter().all(|k| {
            let cid = Self::key_cooldown_id(&provider.id, &k.id);
            self.key_cooldowns
                .get(&cid)
                .is_some_and(|until| *until > now)
        })
    }
}

fn match_provider_model(
    provider: &ExternalProvider,
    requested_model: &str,
) -> Option<(ExternalModelEntry, String)> {
    let req_lower = requested_model.to_ascii_lowercase();
    let prefix = provider
        .model_prefix
        .as_deref()
        .map(str::trim)
        .unwrap_or("");
    let prefix_lower = prefix.to_ascii_lowercase();

    // 1. 精确匹配优先（先匹配带前缀完整名，再匹配裸 alias）
    for entry in &provider.models {
        if !entry.enabled {
            continue;
        }
        for name in provider.effective_model_aliases(entry) {
            if name.eq_ignore_ascii_case(requested_model) {
                let upstream = entry.effective_upstream_model().to_string();
                return Some((entry.clone(), upstream));
            }
        }
    }

    // 2. 通配符匹配（如 "deepseek-*" 或 "*"）
    let mut best_wildcard: Option<(usize, ExternalModelEntry, String)> = None;
    for entry in &provider.models {
        if !entry.enabled || !entry.alias.contains('*') {
            continue;
        }
        let alias_pattern = entry.alias.trim().to_ascii_lowercase();
        let candidates_to_match: Vec<(String, String)> = if !prefix_lower.is_empty() {
            let full_pattern = format!("{}{}", prefix_lower, alias_pattern);
            let stripped = req_lower
                .strip_prefix(&prefix_lower)
                .map(|rest| {
                    let orig_rest = requested_model
                        .get(prefix.len()..)
                        .unwrap_or(requested_model);
                    (rest.to_string(), orig_rest.to_string())
                })
                .unwrap_or_else(|| (req_lower.clone(), requested_model.to_string()));
            vec![
                (full_pattern, stripped.1),
                (alias_pattern.clone(), requested_model.to_string()),
            ]
        } else {
            vec![(alias_pattern.clone(), requested_model.to_string())]
        };

        for (pattern, stripped_req) in candidates_to_match {
            if wildcard_match(&pattern, &req_lower) {
                let specificity = pattern.chars().filter(|c| *c != '*').count();
                let upstream = if entry.upstream_model.trim().is_empty() {
                    stripped_req
                } else {
                    entry.upstream_model.trim().to_string()
                };
                let should_replace = best_wildcard
                    .as_ref()
                    .is_none_or(|(best_spec, _, _)| specificity > *best_spec);
                if should_replace {
                    best_wildcard = Some((specificity, entry.clone(), upstream));
                }
            }
        }
    }

    best_wildcard.map(|(_, entry, upstream)| (entry, upstream))
}

fn find_best_priority_rule<'a>(
    rules: &'a [ModelPriorityRule],
    model: &str,
) -> Option<&'a ModelPriorityRule> {
    // 1. 精确匹配
    if let Some(exact) = rules
        .iter()
        .find(|r| !r.model.trim().is_empty() && r.model.trim().eq_ignore_ascii_case(model))
    {
        return Some(exact);
    }
    // 2. 通配匹配（按非 * 字符数量降序选择最具体的规则）
    let model_lower = model.to_ascii_lowercase();
    rules
        .iter()
        .filter(|r| {
            let pat = r.model.trim();
            !pat.is_empty()
                && pat.contains('*')
                && wildcard_match(&pat.to_ascii_lowercase(), &model_lower)
        })
        .max_by_key(|r| r.model.trim().chars().filter(|c| *c != '*').count())
}

pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }

    pi == p.len()
}
