// Common utilities for request mapping across all protocols
// Provides unified grounding/networking logic

use once_cell::sync::Lazy;
use parking_lot::RwLock;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};

/// 有限容量的图片 SHA-256 指纹黑名单（带 FIFO O(1) 逐项淘汰，防止全量清空导致长会话雪崩）
#[derive(Debug)]
#[allow(dead_code)]
pub struct ImageBlacklist {
    hashes: HashSet<String>,
    order: VecDeque<String>,
    capacity: usize,
}

impl ImageBlacklist {
    pub fn new(capacity: usize) -> Self {
        Self {
            hashes: HashSet::new(),
            order: VecDeque::new(),
            capacity,
        }
    }

    pub fn insert(&mut self, hash: String) {
        if self.hashes.contains(&hash) {
            return;
        }
        if self.hashes.len() >= self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.hashes.remove(&oldest);
            }
        }
        self.hashes.insert(hash.clone());
        self.order.push_back(hash);
    }

    pub fn contains(&self, hash: &str) -> bool {
        self.hashes.contains(hash)
    }

    pub fn len(&self) -> usize {
        self.hashes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty()
    }

    pub fn clear(&mut self) {
        self.hashes.clear();
        self.order.clear();
    }
}

/// 全局已知损坏/无法被 Google 上游视觉解码器处理的图片 SHA-256 指纹黑名单
static CORRUPTED_IMAGE_HASHES: Lazy<RwLock<ImageBlacklist>> =
    Lazy::new(|| RwLock::new(ImageBlacklist::new(2000)));

/// 计算 Base64 图片数据的指纹 (SHA-256)
pub fn calculate_image_hash(b64_data: &str) -> String {
    let clean = b64_data.trim();
    let mut hasher = Sha256::new();
    hasher.update(clean.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// 检查图片是否在已知损坏黑名单中
pub fn is_corrupted_image(b64_data: &str) -> bool {
    let hash = calculate_image_hash(b64_data);
    let blacklist = CORRUPTED_IMAGE_HASHES.read();
    blacklist.contains(&hash)
}

/// 将图片指纹记录到损坏黑名单中
pub fn record_corrupted_image_hash(b64_data: &str) {
    let hash = calculate_image_hash(b64_data);
    let mut blacklist = CORRUPTED_IMAGE_HASHES.write();
    blacklist.insert(hash);
}

/// 清空全局损坏图片黑名单（主要用于单元测试隔离与内存重置）
pub fn clear_corrupted_image_hashes() {
    let mut blacklist = CORRUPTED_IMAGE_HASHES.write();
    blacklist.clear();
}

/// Request configuration after grounding resolution
#[derive(Debug, Clone)]
pub struct RequestConfig {
    /// The request type: "agent", "web_search", or "image_gen"
    pub request_type: String,
    /// Whether to inject the googleSearch tool
    pub inject_google_search: bool,
    /// The final model name (with suffixes stripped)
    pub final_model: String,
    /// Image generation configuration (if request_type is image_gen)
    pub image_config: Option<Value>,
}

pub fn resolve_request_config(
    original_model: &str,
    mapped_model: &str,
    tools: &Option<Vec<Value>>,
    size: Option<&str>,       // [NEW] Image size parameter
    quality: Option<&str>,    // [NEW] Image quality parameter
    image_size: Option<&str>, // [NEW] Direct imageSize parameter (e.g. "4K")
    body: Option<&Value>,     // [NEW] Request body for Gemini native imageConfig
) -> RequestConfig {
    // 1. Image Generation Check (Priority)
    // Detect via the original requested alias OR the account-resolved model name, because the
    // dynamic model rewrite may turn "gemini-3-pro-image" into e.g. "gemini-3.1-flash-image".
    if original_model.to_lowercase().contains("-image") || mapped_model.contains("-image") {
        // [RESOLVE #1694] Improved priority logic:
        // 1. First parse inferred config from model suffix and OpenAI parameters
        let (mut inferred_config, parsed_base_model) =
            parse_image_config_with_params(original_model, size, quality, image_size);

        // 2. Then merge with imageConfig from Gemini request body (if exists)
        if let Some(body_val) = body {
            if let Some(gen_config) = body_val.get("generationConfig") {
                if let Some(body_image_config) = gen_config.get("imageConfig") {
                    tracing::info!(
                        "[Common-Utils] Found imageConfig in body, merging with inferred config from suffix/params"
                    );

                    if let Some(inferred_obj) = inferred_config.as_object_mut() {
                        if let Some(body_obj) = body_image_config.as_object() {
                            // Merge body_obj into inferred_obj
                            for (key, value) in body_obj {
                                // CRITICAL: Only allow body to override if inferred doesn't already have a high-priority value
                                // Specifically, if we inferred imageSize from -4k, don't let body downgrade it if it's missing or standard.
                                let is_size_downgrade = key == "imageSize"
                                    && (value.as_str() == Some("1K") || value.is_null())
                                    && inferred_obj.contains_key("imageSize");

                                if !is_size_downgrade {
                                    inferred_obj.insert(key.clone(), value.clone());
                                } else {
                                    tracing::debug!("[Common-Utils] Shielding inferred imageSize from body downgrade");
                                }
                            }
                        }
                    }
                }
            }
        }

        tracing::info!(
            "[Common-Utils] Final Image Config for {}: {:?}",
            parsed_base_model,
            inferred_config
        );

        // Prefer the account-resolved concrete image model (mapped_model) for the upstream
        // call; fall back to the parsed base of the requested alias if it wasn't resolved.
        let upstream_model = if mapped_model.contains("-image") {
            mapped_model.to_string()
        } else {
            parsed_base_model
        };
        return RequestConfig {
            request_type: "image_gen".to_string(),
            inject_google_search: false,
            final_model: upstream_model,
            image_config: Some(inferred_config),
        };
    }

    // 检测是否有联网工具定义 (内置功能调用)
    let has_networking_tool = detects_networking_tool(tools);
    // 检测是否包含非联网工具 (如 MCP 本地工具)
    let _has_non_networking = contains_non_networking_tool(tools);

    // Strip -online suffix from original model if present (to detect networking intent)
    let is_online_suffix = original_model.ends_with("-online") || mapped_model.ends_with("-online");

    // High-quality grounding allowlist (Only for models known to support search and be relatively 'safe')
    let _is_high_quality_model = mapped_model == "gemini-2.5-flash"
        || mapped_model == "gemini-1.5-pro"
        || mapped_model.starts_with("gemini-1.5-pro-")
        || mapped_model.starts_with("gemini-2.5-flash-")
        || mapped_model.starts_with("gemini-2.0-flash")
        || mapped_model.starts_with("gemini-3-")
        || mapped_model.starts_with("gemini-3.")
        || mapped_model.starts_with("gemini-3.5-")
        || mapped_model.starts_with("gemini-3.8-")
        || mapped_model.starts_with("gemini-pro-")
        || mapped_model.starts_with("gemini-3-flash")
        || mapped_model.starts_with("gemini-3.5-flash")
        || mapped_model.starts_with("gemini-3.8-flash")
        || mapped_model.starts_with("gemini-4")
        || mapped_model.starts_with("agent")
        || mapped_model.contains("claude-3-5-sonnet")
        || mapped_model.contains("claude-3-opus")
        || mapped_model.contains("claude-sonnet")
        || mapped_model.contains("claude-opus")
        || mapped_model.contains("claude-4")
        || mapped_model.contains("claude-5")
        || crate::proxy::model_specs::is_gemini_v3_or_above(mapped_model)
        || crate::proxy::model_specs::is_gemini_v4_or_above(mapped_model);

    // Determine if we should enable networking
    // [FIX] 禁用基于模型的自动联网逻辑，防止图像请求被联网搜索结果覆盖。
    // 仅在用户显式请求联网时启用：1) -online 后缀 2) 携带联网工具定义
    let enable_networking = is_online_suffix || has_networking_tool;

    // The final model to send upstream should be the MAPPED model,
    // but if searching, we MUST ensure the model name is one the backend associates with search.
    // Force a stable search model for search requests.
    let mut final_model = mapped_model.trim_end_matches("-online").to_string();

    // Map explicit preview aliases that have stable physical counterparts.
    // Note: gemini-3-pro-preview / gemini-3.1-pro-preview are intentionally NOT forced
    // to *-high here; dynamic runtime rewrite is handled after account selection.
    final_model = match final_model.as_str() {
        "gemini-3-pro-image-preview" => "gemini-3-pro-image".to_string(),
        "gemini-3-flash-preview" => "gemini-3-flash".to_string(),
        "gemini-3.8-flash" => "gemini-3.8-flash-high".to_string(),
        _ => final_model,
    };

    // [FIX] 不再强行将模型降级为 gemini-2.5-flash，彻底杜绝静默降级
    if enable_networking && !_is_high_quality_model {
        tracing::debug!(
            "[Common-Utils] Request enables web search for model {}",
            final_model
        );
    }

    // [FIX #4160] 非联网请求的 requestType 可配置（agent/standard/none）：
    // Antigravity CLI 1.5.17+ 对 custom-agent 请求按 4× 配额计费，
    // 用户可通过 experimental.request_type_mode 切换为 standard/none 以按 1× 计费
    let request_type_mode = crate::proxy::config::get_request_type_mode();
    let non_networking_request_type = match request_type_mode.as_str() {
        "standard" => "standard",
        "none" => "none",
        _ => "agent",
    };

    let request_config = RequestConfig {
        request_type: if enable_networking {
            "web_search".to_string()
        } else {
            non_networking_request_type.to_string()
        },
        inject_google_search: enable_networking,
        final_model,
        image_config: None,
    };

    tracing::info!(
        "[Common-Utils] Final requestType={} for model {}",
        request_config.request_type,
        request_config.final_model
    );

    request_config
}

/// Legacy wrapper for backward compatibility and simple usage
#[allow(dead_code)]
pub fn parse_image_config(model_name: &str) -> (Value, String) {
    parse_image_config_with_params(model_name, None, None, None)
}

/// Parse image configuration while rejecting an explicit, unsupported `imageSize` value.
/// API handlers should use this variant so invalid client input becomes a boundary error.
pub fn try_parse_image_config_with_params(
    model_name: &str,
    size: Option<&str>,
    quality: Option<&str>,
    image_size: Option<&str>,
) -> Result<(Value, String), String> {
    let image_size = normalize_image_size(image_size)?;
    Ok(parse_image_config_with_normalized_params(
        model_name, size, quality, image_size,
    ))
}

/// Extended version that accepts OpenAI size and quality parameters
///
/// This function supports parsing image configuration from:
/// 1. Direct imageSize parameter - takes highest priority
/// 2. OpenAI API parameters (size, quality) - medium priority
/// 3. Model name suffixes (e.g., -16x9, -4k) - fallback
///
/// # Arguments
/// * `model_name` - The model name (may contain suffixes like -16x9-4k)
/// * `size` - Optional OpenAI size parameter (e.g., "1280x720", "1792x1024")
/// * `quality` - Optional OpenAI quality parameter ("standard", "hd", "medium")
/// * `image_size` - Optional direct Gemini imageSize parameter ("2K", "4K")
///
/// # Returns
/// (image_config, clean_model_name) where image_config contains aspectRatio and optionally imageSize
pub fn parse_image_config_with_params(
    model_name: &str,
    size: Option<&str>,
    quality: Option<&str>,
    image_size: Option<&str>,
) -> (Value, String) {
    // Legacy internal callers cannot return an HTTP boundary error. Invalid explicit values are
    // ignored here; public API handlers use `try_parse_image_config_with_params` instead.
    let image_size = normalize_image_size(image_size).ok().flatten();
    parse_image_config_with_normalized_params(model_name, size, quality, image_size)
}

fn parse_image_config_with_normalized_params(
    model_name: &str,
    size: Option<&str>,
    quality: Option<&str>,
    image_size: Option<&'static str>,
) -> (Value, String) {
    let mut aspect_ratio = "1:1";

    // 1. 优先从 size 参数解析宽高比
    if let Some(parsed_ratio) = size.and_then(image_aspect_ratio_from_size) {
        aspect_ratio = parsed_ratio;
    } else {
        // 2. 回退到模型后缀解析（保持向后兼容）
        if model_name.contains("-21x9") || model_name.contains("-21-9") {
            aspect_ratio = "21:9";
        } else if model_name.contains("-16x9") || model_name.contains("-16-9") {
            aspect_ratio = "16:9";
        } else if model_name.contains("-9x16") || model_name.contains("-9-16") {
            aspect_ratio = "9:16";
        } else if model_name.contains("-4x3") || model_name.contains("-4-3") {
            aspect_ratio = "4:3";
        } else if model_name.contains("-3x4") || model_name.contains("-3-4") {
            aspect_ratio = "3:4";
        } else if model_name.contains("-3x2") || model_name.contains("-3-2") {
            aspect_ratio = "3:2";
        } else if model_name.contains("-2x3") || model_name.contains("-2-3") {
            aspect_ratio = "2:3";
        } else if model_name.contains("-5x4") || model_name.contains("-5-4") {
            aspect_ratio = "5:4";
        } else if model_name.contains("-4x5") || model_name.contains("-4-5") {
            aspect_ratio = "4:5";
        } else if model_name.contains("-1x1") || model_name.contains("-1-1") {
            aspect_ratio = "1:1";
        }
    }

    let mut config = serde_json::Map::new();
    config.insert("aspectRatio".to_string(), json!(aspect_ratio));

    // [NEW] 0. 最高优先级：直接使用 image_size 参数
    if let Some(image_size) = image_size {
        config.insert("imageSize".to_string(), json!(image_size));
    } else {
        // 3. 优先从 quality 参数解析分辨率
        if let Some(image_size) = quality.and_then(image_size_from_quality) {
            config.insert("imageSize".to_string(), json!(image_size));
        } else {
            // 4. 回退到模型后缀解析（保持向后兼容）
            let is_hd = model_name.contains("-4k") || model_name.contains("-hd");
            let is_2k = model_name.contains("-2k");
            let is_1k = model_name.contains("-1k") || model_name.contains("-standard");

            if is_hd {
                config.insert("imageSize".to_string(), json!("4K"));
            } else if is_2k {
                config.insert("imageSize".to_string(), json!("2K"));
            } else if is_1k {
                config.insert("imageSize".to_string(), json!("1K"));
            }
        }
    }

    let clean_model_name = clean_image_model_name(model_name);

    (serde_json::Value::Object(config), clean_model_name)
}

fn normalize_image_size(image_size: Option<&str>) -> Result<Option<&'static str>, String> {
    let Some(image_size) = image_size.map(str::trim) else {
        return Ok(None);
    };

    if image_size.is_empty() || image_size.eq_ignore_ascii_case("auto") {
        return Ok(None);
    }

    match image_size.to_ascii_lowercase().as_str() {
        "1k" => Ok(Some("1K")),
        "2k" => Ok(Some("2K")),
        "4k" => Ok(Some("4K")),
        _ => Err("Invalid image_size: expected one of 1K, 2K, 4K, or auto".to_string()),
    }
}

fn image_size_from_quality(quality: &str) -> Option<&'static str> {
    match quality.trim().to_ascii_lowercase().as_str() {
        "low" | "standard" | "1k" => Some("1K"),
        "medium" | "2k" => Some("2K"),
        "high" | "hd" | "4k" => Some("4K"),
        "auto" | "" => None,
        _ => None,
    }
}

/// Helper function to clean image model names by removing resolution/aspect-ratio suffixes.
/// E.g., "gemini-3.1-flash-image-16x9-4k" -> "gemini-3.1-flash-image"
fn clean_image_model_name(model_name: &str) -> String {
    let mut clean_name = model_name.to_lowercase();

    // Ordered list of known suffixes to strip
    let suffixes = [
        "-4k",
        "-2k",
        "-1k",
        "-hd",
        "-standard",
        "-medium",
        "-21x9",
        "-21-9",
        "-16x9",
        "-16-9",
        "-9x16",
        "-9-16",
        "-4x3",
        "-4-3",
        "-3x4",
        "-3-4",
        "-3x2",
        "-3-2",
        "-2x3",
        "-2-3",
        "-5x4",
        "-5-4",
        "-4x5",
        "-4-5",
        "-1x1",
        "-1-1",
    ];

    // Repeatedly strip suffixes until no more are found
    let mut changed = true;
    while changed {
        changed = false;
        for suffix in &suffixes {
            if clean_name.ends_with(suffix) {
                clean_name.truncate(clean_name.len() - suffix.len());
                changed = true;
            }
        }
    }

    clean_name
}

/// 动态计算宽高比（解决硬编码问题）
///
/// 从 "WIDTHxHEIGHT" 格式的字符串解析并计算宽高比，
/// 使用容差匹配常见的标准比例。
///
/// # Arguments
/// * `size` - 尺寸字符串，格式为 "WIDTHxHEIGHT" (e.g., "1280x720", "1792x1024")
///
/// # Returns
/// 标准宽高比字符串 ("1:1", "16:9", "9:16", "4:3", "3:4", "21:9")
pub fn image_aspect_ratio_from_size(size: &str) -> Option<&'static str> {
    let size = size.trim();
    if size.is_empty() || size.eq_ignore_ascii_case("auto") {
        return None;
    }

    // 0. Explicitly check known aspect ratios first
    match size {
        "21:9" => return Some("21:9"),
        "16:9" => return Some("16:9"),
        "9:16" => return Some("9:16"),
        "4:3" => return Some("4:3"),
        "3:4" => return Some("3:4"),
        "3:2" => return Some("3:2"),
        "2:3" => return Some("2:3"),
        "5:4" => return Some("5:4"),
        "4:5" => return Some("4:5"),
        "1:1" => return Some("1:1"),
        _ => {}
    }

    if let Some((w_str, h_str)) = size.split_once('x') {
        if let (Ok(width), Ok(height)) = (w_str.parse::<f64>(), h_str.parse::<f64>()) {
            if width > 0.0 && height > 0.0 {
                let ratio = width / height;

                // 容差匹配常见比例（容差 0.05，避免 3:4 和 2:3 重叠）
                if (ratio - 21.0 / 9.0).abs() < 0.05 {
                    return Some("21:9");
                }
                if (ratio - 16.0 / 9.0).abs() < 0.05 {
                    return Some("16:9");
                }
                if (ratio - 4.0 / 3.0).abs() < 0.05 {
                    return Some("4:3");
                }
                if (ratio - 3.0 / 4.0).abs() < 0.05 {
                    return Some("3:4");
                }
                if (ratio - 9.0 / 16.0).abs() < 0.05 {
                    return Some("9:16");
                }
                if (ratio - 3.0 / 2.0).abs() < 0.05 {
                    return Some("3:2");
                }
                if (ratio - 2.0 / 3.0).abs() < 0.05 {
                    return Some("2:3");
                }
                if (ratio - 5.0 / 4.0).abs() < 0.05 {
                    return Some("5:4");
                }
                if (ratio - 4.0 / 5.0).abs() < 0.05 {
                    return Some("4:5");
                }
                if (ratio - 1.0).abs() < 0.05 {
                    return Some("1:1");
                }
            }
        }
    }

    None
}

#[cfg(test)]
fn calculate_aspect_ratio_from_size(size: &str) -> &'static str {
    image_aspect_ratio_from_size(size).unwrap_or("1:1")
}

/// Inject current googleSearch tool and ensure no duplicate legacy search tools.
/// When client-defined function tools are present, skips googleSearch to avoid client-side empty/unknown tool dispatch errors.
pub fn inject_google_search_tool(body: &mut Value, _mapped_model: Option<&str>) {
    if let Some(obj) = body.as_object_mut() {
        let tools_entry = obj.entry("tools").or_insert_with(|| json!([]));
        if let Some(tools_arr) = tools_entry.as_array_mut() {
            let has_functions = tools_arr.iter().any(|t| {
                t.as_object().map_or(false, |o| {
                    o.contains_key("functionDeclarations")
                        || o.contains_key("function_declarations")
                })
            });

            // [STABILITY GUARD] 如果客户端自身已经定义了函数工具 (functionDeclarations / function_declarations)，
            // 不强行注入 googleSearch 工具。防止服务端接地调用导致客户端无法分发、空工具调用或报未知工具错误。
            if has_functions {
                tracing::debug!(
                    "Skipping googleSearch injection: functionDeclarations present, avoiding client tool dispatch conflicts"
                );
                return;
            }

            // 首先清理掉已存在的 googleSearch 或 googleSearchRetrieval，以防重复产生冲突
            tools_arr.retain(|t| {
                if let Some(o) = t.as_object() {
                    !(o.contains_key("googleSearch")
                        || o.contains_key("google_search")
                        || o.contains_key("googleSearchRetrieval"))
                } else {
                    true
                }
            });

            // 注入统一的 googleSearch (v1internal 规范)
            tools_arr.push(json!({
                "googleSearch": {}
            }));
        }
    }
}

/// 深度迭代清理客户端发送的 [undefined] 脏字符串，防止 Gemini 接口校验失败
pub fn deep_clean_undefined(value: &mut Value, depth: usize) {
    if depth > 10 {
        return;
    }
    match value {
        Value::Object(map) => {
            // 移除值为 "[undefined]" 的键
            map.retain(|_, v| {
                if let Some(s) = v.as_str() {
                    s != "[undefined]"
                } else {
                    true
                }
            });
            // 递归处理嵌套
            for v in map.values_mut() {
                deep_clean_undefined(v, depth + 1);
            }
        }
        Value::Array(arr) => {
            for v in arr.iter_mut() {
                deep_clean_undefined(v, depth + 1);
            }
        }
        _ => {}
    }
}

/// Detects if the tool list contains a request for networking/web search.
/// Supported keywords: "web_search", "google_search", "web_search_20250305"
pub fn detects_networking_tool(tools: &Option<Vec<Value>>) -> bool {
    if let Some(list) = tools {
        for tool in list {
            // 1. 直发风格 (Claude/Simple OpenAI/Anthropic Builtin/Vertex): { "name": "..." } 或 { "type": "..." }
            if let Some(n) = tool.get("name").and_then(|v| v.as_str()) {
                if n == "web_search"
                    || n == "google_search"
                    || n == "web_search_20250305"
                    || n == "google_search_retrieval"
                    || n == "builtin_web_search"
                {
                    return true;
                }
            }

            if let Some(t) = tool.get("type").and_then(|v| v.as_str()) {
                if t == "web_search_20250305"
                    || t == "google_search"
                    || t == "web_search"
                    || t == "google_search_retrieval"
                    || t == "builtin_web_search"
                {
                    return true;
                }
            }

            // 2. OpenAI 嵌套风格: { "type": "function", "function": { "name": "..." } }
            if let Some(func) = tool.get("function") {
                if let Some(n) = func.get("name").and_then(|v| v.as_str()) {
                    let keywords = [
                        "web_search",
                        "google_search",
                        "web_search_20250305",
                        "google_search_retrieval",
                        "builtin_web_search",
                    ];
                    if keywords.contains(&n) {
                        return true;
                    }
                }
            }

            // 3. Gemini 原生风格: { "functionDeclarations": [ { "name": "..." } ] }
            if let Some(decls) = tool.get("functionDeclarations").and_then(|v| v.as_array()) {
                for decl in decls {
                    if let Some(n) = decl.get("name").and_then(|v| v.as_str()) {
                        if n == "web_search"
                            || n == "google_search"
                            || n == "google_search_retrieval"
                            || n == "builtin_web_search"
                        {
                            return true;
                        }
                    }
                }
            }

            // 4. Gemini googleSearch 声明 (含 googleSearchRetrieval 变体)
            if tool.get("googleSearch").is_some() || tool.get("googleSearchRetrieval").is_some() {
                return true;
            }
        }
    }
    false
}

/// 探测是否包含非联网相关的本地函数工具
pub fn contains_non_networking_tool(tools: &Option<Vec<Value>>) -> bool {
    if let Some(list) = tools {
        for tool in list {
            let mut is_networking = false;

            // 简单逻辑：如果它是一个函数声明且名字不是联网关键词，则视为非联网工具
            if let Some(n) = tool.get("name").and_then(|v| v.as_str()) {
                let keywords = [
                    "web_search",
                    "google_search",
                    "web_search_20250305",
                    "google_search_retrieval",
                    "builtin_web_search",
                ];
                if keywords.contains(&n) {
                    is_networking = true;
                }
            } else if let Some(func) = tool.get("function") {
                if let Some(n) = func.get("name").and_then(|v| v.as_str()) {
                    let keywords = [
                        "web_search",
                        "google_search",
                        "web_search_20250305",
                        "google_search_retrieval",
                        "builtin_web_search",
                    ];
                    if keywords.contains(&n) {
                        is_networking = true;
                    }
                }
            } else if tool.get("googleSearch").is_some()
                || tool.get("googleSearchRetrieval").is_some()
            {
                is_networking = true;
            } else if tool.get("functionDeclarations").is_some() {
                // 如果是 Gemini 风格的 functionDeclarations，进去看一眼
                if let Some(decls) = tool.get("functionDeclarations").and_then(|v| v.as_array()) {
                    for decl in decls {
                        if let Some(n) = decl.get("name").and_then(|v| v.as_str()) {
                            let keywords = [
                                "web_search",
                                "google_search",
                                "google_search_retrieval",
                                "builtin_web_search",
                            ];
                            if !keywords.contains(&n) {
                                return true; // 发现本地函数
                            }
                        }
                    }
                }
                is_networking = true; // 即使全是联网，外层也标记为联网
            }

            if !is_networking {
                return true;
            }
        }
    }
    false
}

/// 将 Claude 的 tool_choice 规范化映射为 Google Gemini 标准的 toolConfig
/// 遵循“客户端有就传，没有就不传”原则：支持 auto, any, tool, none 及字符串简写
pub fn map_claude_tool_choice_to_gemini(tool_choice: &Value) -> Option<Value> {
    if let Some(s) = tool_choice.as_str() {
        match s.to_lowercase().as_str() {
            "auto" => Some(json!({
                "functionCallingConfig": { "mode": "AUTO" }
            })),
            "any" | "required" => Some(json!({
                "functionCallingConfig": { "mode": "ANY" }
            })),
            "none" => Some(json!({
                "functionCallingConfig": { "mode": "NONE" }
            })),
            _ => None,
        }
    } else if let Some(obj) = tool_choice.as_object() {
        let choice_type = obj.get("type").and_then(Value::as_str)?;
        match choice_type.to_lowercase().as_str() {
            "auto" => Some(json!({
                "functionCallingConfig": { "mode": "AUTO" }
            })),
            "any" => Some(json!({
                "functionCallingConfig": { "mode": "ANY" }
            })),
            "tool" => {
                let name = obj.get("name").and_then(Value::as_str)?;
                Some(json!({
                    "functionCallingConfig": {
                        "mode": "ANY",
                        "allowedFunctionNames": [name]
                    }
                }))
            }
            "none" => Some(json!({
                "functionCallingConfig": { "mode": "NONE" }
            })),
            _ => None,
        }
    } else {
        None
    }
}

/// 将 OpenAI 的 tool_choice 规范化映射为 Google Gemini 标准的 toolConfig
/// 遵循“客户端有就传，没有就不传”原则：支持 "auto", "required", "none" 及 {"type": "function", "function": {"name": "..."}}
pub fn map_openai_tool_choice_to_gemini(tool_choice: &Value) -> Option<Value> {
    if let Some(s) = tool_choice.as_str() {
        match s.to_lowercase().as_str() {
            "auto" => Some(json!({
                "functionCallingConfig": { "mode": "AUTO" }
            })),
            "required" => Some(json!({
                "functionCallingConfig": { "mode": "ANY" }
            })),
            "none" => Some(json!({
                "functionCallingConfig": { "mode": "NONE" }
            })),
            _ => None,
        }
    } else if let Some(obj) = tool_choice.as_object() {
        let choice_type = obj.get("type").and_then(Value::as_str);
        if choice_type == Some("function") {
            let func_name = obj
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .or_else(|| obj.get("name").and_then(Value::as_str))?;
            Some(json!({
                "functionCallingConfig": {
                    "mode": "ANY",
                    "allowedFunctionNames": [func_name]
                }
            }))
        } else {
            None
        }
    } else {
        None
    }
}

/// 检测是否携带任何工具定义 (无论是本地函数还是联网工具)
pub fn has_any_tools(tools: &Option<Vec<Value>>) -> bool {
    if let Some(list) = tools {
        !list.is_empty()
    } else {
        false
    }
}

/// 分流 A: 识别客户端发起的原生压缩总结请求 (Compaction Summary Request)
/// 覆盖 Claude Desktop、Claude Code、Stainless SDK 等主流客户端发起的自动会话压缩。
/// 流水线层应将其识别为最高优先级的“生命线请求”，绝对予以无条件透传放行。
pub fn is_compaction_request_text(text: &str) -> bool {
    text.contains("continuation summary")
        || text.contains("wrap your summary")
        || text.contains("conversation history will be replaced")
        || text.contains("Summarize this coding conversation")
        || text.contains("write a concise summary")
        || text.contains("summarize the conversation so far")
        || text.contains("compact the conversation")
        || text.contains("tasked with summarizing conversations")
        || text.contains("summary of the conversation")
        || text.contains("Reactive compact")
        || text.contains("<summary>")
        || text.contains("</summary>")
        || text.contains("This conversation is too long")
}

/// 分流 B: 识别已完成压缩提纯的会话接续请求 (Post-Compaction Continuation)
/// 当会话在客户端成功生成 compact_boundary 或注入历史摘要后，后续接续轮次携带此特征。
/// 流水线层应给予其永久豁免保护，绝不再执行二次伪装拦截，由底层 1M 超大上下文平滑承接。
fn contains_compact_boundary_tag(text: &str) -> bool {
    text.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("<compact_boundary>")
            || trimmed.starts_with("<compact_boundary ")
            || trimmed.starts_with("</compact_boundary>")
    })
}

pub fn is_post_compaction_continuation_text(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("This session is being continued from a previous conversation")
        || contains_compact_boundary_tag(text)
        || trimmed.starts_with("previous conversation that ran out of context")
        || text.contains(
            "This session is being continued from a previous conversation that ran out of context",
        )
        || (trimmed.starts_with("<summary>") || text.contains("\n<summary>"))
            && text.contains("previous conversation")
}

/// 检查 contents 中是否包含工具调用或工具返回结果 (表明处于多轮 Agent 会话中)
pub fn contents_has_tool_interactions(contents: &Value) -> bool {
    if let Some(arr) = contents.as_array() {
        for msg in arr {
            if let Some(parts) = msg.get("parts").and_then(|p| p.as_array()) {
                for part in parts {
                    if part.get("functionCall").is_some()
                        || part.get("functionResponse").is_some()
                        || part.get("tool_use").is_some()
                        || part.get("tool_result").is_some()
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    // ============ requestId 与 session_id 的关系 ============

    /// 会话段必须**稳定**（同一 session 多次请求共享，贴近官方 conversationId 语义），
    /// 但整体 ID 每次唯一（含 unixMs + 轨迹段 → 幂等隔离）。
    #[test]
    fn test_post_compaction_continuation_ignores_prose_and_code_references() {
        assert!(!is_post_compaction_continuation_text(
            "Found references to `compact_boundary` in common_utils.rs"
        ));
        assert!(!is_post_compaction_continuation_text(
            r#"rg -n "compact_boundary|compaction" src-tauri/src/proxy/"#
        ));
        assert!(!is_post_compaction_continuation_text(
            r#"|| text.contains("compact_boundary")"#
        ));
        assert!(!is_post_compaction_continuation_text(
            r#"let x = "<compact_boundary>";"#
        ));
        assert!(!is_post_compaction_continuation_text(
            "We noticed previous conversation mentioned <summary> tags inside inline prose."
        ));

        assert!(is_post_compaction_continuation_text(
            "<compact_boundary>Second compaction happened</compact_boundary>"
        ));
        assert!(is_post_compaction_continuation_text(
            "<compact_boundary reason=\"auto\"/>"
        ));
        assert!(is_post_compaction_continuation_text(
            "This session is being continued from a previous conversation that ran out of context."
        ));
        assert!(is_post_compaction_continuation_text(
            "Here is the summary of what we did from previous conversation:\n<summary>\n1. Done\n</summary>"
        ));
    }

    #[test]
    fn test_official_request_id_stable_conversation_unique_overall() {
        let a = build_official_request_id("sess-aaaabbbbccccdddd", 3);
        let b = build_official_request_id("sess-aaaabbbbccccdddd", 3);
        assert_eq!(
            a.split('/').nth(1),
            b.split('/').nth(1),
            "同一 session 的会话段必须稳定"
        );
        assert_ne!(a, b, "整体 requestId 必须每次唯一（幂等隔离）");
        assert_eq!(
            a.split('/').count(),
            5,
            "官方形态为 5 段：agent/conversation/unixMs/trajectory/step"
        );
        assert!(a.starts_with("agent/"));
        assert!(a.ends_with("/3"));
    }

    /// requestId **不得**泄露网关内部 blended session_id 的原文。
    #[test]
    fn test_official_request_id_never_exposes_raw_session() {
        let sid = "sess-deadbeefcafe1234";
        let id = build_official_request_id(sid, 1);
        assert!(
            !id.contains(sid),
            "requestId 不得包含 session_id 原文（应为单向哈希派生）"
        );
    }

    /// 不同会话（主 agent / 子 agent 并发）必须产出不同会话段 —— 隔离性保持。
    #[test]
    fn test_official_request_id_separates_concurrent_sessions() {
        let main = build_official_request_id("sess-main-00000001", 1);
        let sub = build_official_request_id("sess-sub-00000002", 1);
        assert_ne!(
            main.split('/').nth(1),
            sub.split('/').nth(1),
            "不同 session 的会话段必须不同（主子 agent 隔离）"
        );
    }

    /// 空 session 时退化为随机会话段，不 panic 且仍为 5 段。
    #[test]
    fn test_official_request_id_handles_empty_session() {
        let id = build_official_request_id("", 7);
        assert_eq!(id.split('/').count(), 5);
        assert!(id.ends_with("/7"));
    }

    #[test]
    fn test_high_quality_model_auto_grounding() {
        // Auto-grounding is currently disabled by default due to conflict with image gen
        let config =
            resolve_request_config("gpt-4o", "gemini-2.5-flash", &None, None, None, None, None);
        assert_eq!(config.request_type, "agent");
        assert!(!config.inject_google_search);
    }

    #[test]
    fn test_gemini_native_tool_detection() {
        let tools = Some(vec![json!({
            "functionDeclarations": [
                { "name": "web_search", "parameters": {} }
            ]
        })]);
        assert!(detects_networking_tool(&tools));
    }

    #[test]
    fn test_online_suffix_force_grounding() {
        let config = resolve_request_config(
            "gemini-3-flash-online",
            "gemini-3-flash",
            &None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(config.request_type, "web_search");
        assert!(config.inject_google_search);
        assert_eq!(config.final_model, "gemini-3-flash");
    }

    #[test]
    fn test_issue_3937_gemini_38_flash_online_grounding() {
        let config = resolve_request_config(
            "gemini-3.8-flash-online",
            "gemini-3.8-flash-high",
            &None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(config.request_type, "web_search");
        assert!(config.inject_google_search);
        assert_eq!(config.final_model, "gemini-3.8-flash-high");

        let config_bare = resolve_request_config(
            "gemini-3.8-flash-online",
            "gemini-3.8-flash",
            &None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(config_bare.request_type, "web_search");
        assert!(config_bare.inject_google_search);
        assert_eq!(config_bare.final_model, "gemini-3.8-flash-high");
    }

    #[test]
    fn test_default_no_grounding() {
        let config = resolve_request_config(
            "claude-sonnet",
            "gemini-3-flash",
            &None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(config.request_type, "agent");
        assert!(!config.inject_google_search);
    }

    #[test]
    fn test_image_model_excluded() {
        let config = resolve_request_config(
            "gemini-3-pro-image",
            "gemini-3-pro-image",
            &None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(config.request_type, "image_gen");
        assert!(!config.inject_google_search);
    }

    #[test]
    fn test_image_2k_and_ultrawide_config() {
        // Test 2K
        let (config_2k, _) = parse_image_config("gemini-3-pro-image-2k");
        assert_eq!(config_2k["imageSize"], "2K");

        // Test 21:9
        let (config_21x9, _) = parse_image_config("gemini-3-pro-image-21x9");
        assert_eq!(config_21x9["aspectRatio"], "21:9");

        // Test Combined (if logic allows, though suffix parsing is greedy)
        let (config_combined, _) = parse_image_config("gemini-3-pro-image-2k-21x9");
        assert_eq!(config_combined["imageSize"], "2K");
        assert_eq!(config_combined["aspectRatio"], "21:9");

        // Test 4K + 21:9
        let (config_4k_wide, _) = parse_image_config("gemini-3-pro-image-4k-21x9");
        assert_eq!(config_4k_wide["imageSize"], "4K");
        assert_eq!(config_4k_wide["aspectRatio"], "21:9");
    }

    #[test]
    fn test_parse_image_config_with_openai_params() {
        // Test quality parameter mapping
        let (config_hd, model_hd) =
            parse_image_config_with_params("gemini-3-pro-image", None, Some("hd"), None);
        assert_eq!(config_hd["imageSize"], "4K");
        assert_eq!(config_hd["aspectRatio"], "1:1");
        assert_eq!(model_hd, "gemini-3-pro-image");

        let (config_medium, model_medium) =
            parse_image_config_with_params("gemini-3-pro-image", None, Some("medium"), None);
        assert_eq!(config_medium["imageSize"], "2K");
        assert_eq!(model_medium, "gemini-3-pro-image");

        let (config_standard, model_standard) =
            parse_image_config_with_params("gemini-3-pro-image", None, Some("standard"), None);
        assert_eq!(config_standard["imageSize"], "1K");
        assert_eq!(model_standard, "gemini-3-pro-image");

        // Test size parameter mapping with dynamic calculation
        let (config_16_9, model_16_9) =
            parse_image_config_with_params("gemini-3-pro-image", Some("1280x720"), None, None);
        assert_eq!(config_16_9["aspectRatio"], "16:9");
        assert_eq!(model_16_9, "gemini-3-pro-image");

        let (config_9_16, model_9_16) =
            parse_image_config_with_params("gemini-3-pro-image", Some("720x1280"), None, None);
        assert_eq!(config_9_16["aspectRatio"], "9:16");
        assert_eq!(model_9_16, "gemini-3-pro-image");

        let (config_4_3, model_4_3) =
            parse_image_config_with_params("gemini-3-pro-image", Some("800x600"), None, None);
        assert_eq!(config_4_3["aspectRatio"], "4:3");
        assert_eq!(model_4_3, "gemini-3-pro-image");

        // Test combined size + quality
        let (config_combined, model_combined) = parse_image_config_with_params(
            "gemini-3-pro-image",
            Some("1920x1080"),
            Some("hd"),
            None,
        );
        assert_eq!(config_combined["aspectRatio"], "16:9");
        assert_eq!(config_combined["imageSize"], "4K");
        assert_eq!(model_combined, "gemini-3-pro-image");

        // Test backward compatibility: model suffix takes precedence when no params
        let (config_compat, model_compat) =
            parse_image_config_with_params("gemini-3-pro-image-16x9-4k", None, None, None);
        assert_eq!(config_compat["aspectRatio"], "16:9");
        assert_eq!(config_compat["imageSize"], "4K");
        assert_eq!(model_compat, "gemini-3-pro-image");

        // Test parameter priority: params override model suffix
        let (config_override, model_override) = parse_image_config_with_params(
            "gemini-3-pro-image-1x1-2k",
            Some("1280x720"),
            Some("hd"),
            None,
        );
        assert_eq!(config_override["aspectRatio"], "16:9"); // from size param, not model suffix
        assert_eq!(config_override["imageSize"], "4K"); // from quality param, not model suffix
        assert_eq!(model_override, "gemini-3-pro-image");
    }

    #[test]
    fn test_clean_image_model_name() {
        assert_eq!(
            clean_image_model_name("gemini-3.1-flash-image"),
            "gemini-3.1-flash-image"
        );
        assert_eq!(
            clean_image_model_name("gemini-3.1-flash-image-4k"),
            "gemini-3.1-flash-image"
        );
        assert_eq!(
            clean_image_model_name("gemini-3-pro-image-16x9"),
            "gemini-3-pro-image"
        );
        assert_eq!(
            clean_image_model_name("gemini-3-pro-image-16x9-4k"),
            "gemini-3-pro-image"
        );
        // Test varying order
        assert_eq!(
            clean_image_model_name("gemini-3.1-flash-image-4k-16x9"),
            "gemini-3.1-flash-image"
        );
        assert_eq!(
            clean_image_model_name("gemini-3.1-flash-image-16-9-hd"),
            "gemini-3.1-flash-image"
        );
        assert_eq!(
            clean_image_model_name("gemini-3.1-flash-image-2k-9x16"),
            "gemini-3.1-flash-image"
        );
        assert_eq!(
            clean_image_model_name("gemini-3.1-flash-image-1x1"),
            "gemini-3.1-flash-image"
        );
        assert_eq!(
            clean_image_model_name("gemini-3.1-flash-image-standard"),
            "gemini-3.1-flash-image"
        );
        assert_eq!(
            clean_image_model_name("gemini-3.1-flash-image-medium"),
            "gemini-3.1-flash-image"
        );
        assert_eq!(
            clean_image_model_name("gemini-3.1-flash-image-21-9-4k"),
            "gemini-3.1-flash-image"
        );
    }

    #[test]
    fn test_calculate_aspect_ratio_from_size() {
        // Test standard OpenAI sizes
        assert_eq!(calculate_aspect_ratio_from_size("1280x720"), "16:9");
        assert_eq!(calculate_aspect_ratio_from_size("1920x1080"), "16:9");
        assert_eq!(calculate_aspect_ratio_from_size("720x1280"), "9:16");
        assert_eq!(calculate_aspect_ratio_from_size("1080x1920"), "9:16");
        assert_eq!(calculate_aspect_ratio_from_size("1024x1024"), "1:1");
        assert_eq!(calculate_aspect_ratio_from_size("800x600"), "4:3");
        assert_eq!(calculate_aspect_ratio_from_size("600x800"), "3:4");
        assert_eq!(calculate_aspect_ratio_from_size("2560x1080"), "21:9");

        // [NEW] Test new aspect ratios
        assert_eq!(calculate_aspect_ratio_from_size("1500x1000"), "3:2");
        assert_eq!(calculate_aspect_ratio_from_size("1000x1500"), "2:3");
        assert_eq!(calculate_aspect_ratio_from_size("1250x1000"), "5:4");
        assert_eq!(calculate_aspect_ratio_from_size("1000x1250"), "4:5");

        // [NEW] Test direct aspect ratio strings
        assert_eq!(calculate_aspect_ratio_from_size("21:9"), "21:9");
        assert_eq!(calculate_aspect_ratio_from_size("16:9"), "16:9");
        assert_eq!(calculate_aspect_ratio_from_size("1:1"), "1:1");

        // Test edge cases
        assert_eq!(calculate_aspect_ratio_from_size("invalid"), "1:1");
        assert_eq!(calculate_aspect_ratio_from_size("1920x0"), "1:1");
        assert_eq!(calculate_aspect_ratio_from_size("0x1080"), "1:1");
        assert_eq!(calculate_aspect_ratio_from_size("abc x def"), "1:1");
    }

    #[test]
    fn test_image_config_merging_priority() {
        // Case 1: Body contains empty/default imageSize, suffix contains -4k
        // Expected: Should KEEP 4K from suffix
        let body = json!({
            "generationConfig": {
                "imageConfig": {
                    "aspectRatio": "1:1",
                    "imageSize": "1K" // Simulated downgrade from client
                }
            }
        });
        let config = resolve_request_config(
            "gemini-3-pro-image-4k",
            "gemini-3-pro-image",
            &None,
            None,
            None,
            None,
            Some(&body),
        );
        let image_config = config.image_config.unwrap();
        assert_eq!(
            image_config["imageSize"], "4K",
            "Should shield inferred 4K from body downgrade"
        );
        assert_eq!(
            image_config["aspectRatio"], "1:1",
            "Should take aspectRatio from body"
        );

        // Case 2: Suffix contains -16-9, Body contains aspectRatio: 1:1
        // Expected: Body overrides suffix for aspectRatio (since it's not a 'downgrade' shield case yet, only size is shielded)
        let body_2 = json!({
            "generationConfig": {
                "imageConfig": {
                    "aspectRatio": "1:1"
                }
            }
        });
        let config_2 = resolve_request_config(
            "gemini-3-pro-image-16x9",
            "gemini-3-pro-image",
            &None,
            None,
            None,
            None,
            Some(&body_2),
        );
        let image_config_2 = config_2.image_config.unwrap();
        assert_eq!(
            image_config_2["aspectRatio"], "1:1",
            "Body should be allowed to override aspectRatio"
        );
    }

    #[test]
    fn test_image_size_priority() {
        // Case 1: imageSize param overrides quality
        // Expected: "4K" from imageSize param
        let (config_1, _) = parse_image_config_with_params(
            "gemini-3-pro-image",
            None,
            Some("standard"), // would be 1K
            Some("4K"),       // should override
        );
        assert_eq!(config_1["imageSize"], "4K");

        // Case 2: imageSize param overrides suffix
        // Expected: "2K" from imageSize param
        let (config_2, _) = parse_image_config_with_params(
            "gemini-3-pro-image-4k", // would be 4K
            None,
            None,
            Some("2K"), // should override
        );
        assert_eq!(config_2["imageSize"], "2K");

        // Case 3: imageSize param + size param + quality param
        // Expected: "4K" from imageSize, "16:9" from size
        let (config_3, _) = parse_image_config_with_params(
            "gemini-3-pro-image",
            Some("1920x1080"), // 16:9
            Some("standard"),  // 1K (ignored)
            Some("4K"),        // 4K (priority)
        );
        assert_eq!(config_3["imageSize"], "4K");
        assert_eq!(config_3["aspectRatio"], "16:9");
    }

    #[test]
    fn image_quality_aliases_map_to_unified_image_sizes() {
        let cases = [
            ("low", "1K"),
            ("standard", "1K"),
            ("1k", "1K"),
            ("medium", "2K"),
            ("2k", "2K"),
            ("high", "4K"),
            ("hd", "4K"),
            ("4k", "4K"),
        ];
        for (quality, expected) in cases {
            let (config, _) = try_parse_image_config_with_params(
                "gemini-3.1-flash-image",
                None,
                Some(quality),
                None,
            )
            .expect("quality alias must parse");
            assert_eq!(config["imageSize"], expected, "quality={quality}");
        }
    }

    #[test]
    fn image_size_priority_and_auto_fallback_are_enforced() {
        let (explicit, _) = try_parse_image_config_with_params(
            "gemini-3.1-flash-image-1k",
            None,
            Some("high"),
            Some("2k"),
        )
        .expect("case-insensitive explicit image size");
        assert_eq!(explicit["imageSize"], "2K");

        let (quality, _) = try_parse_image_config_with_params(
            "gemini-3.1-flash-image-1k",
            None,
            Some("medium"),
            None,
        )
        .expect("quality overrides suffix");
        assert_eq!(quality["imageSize"], "2K");

        for quality in [Some("auto"), Some(""), None] {
            let (fallback, _) = try_parse_image_config_with_params(
                "gemini-3.1-flash-image-4k",
                None,
                quality,
                Some("auto"),
            )
            .expect("auto values fall back to suffix");
            assert_eq!(fallback["imageSize"], "4K");
        }

        let (upstream_default, _) =
            try_parse_image_config_with_params("gemini-3.1-flash-image", None, Some("auto"), None)
                .expect("auto without suffix uses upstream default");
        assert!(upstream_default.get("imageSize").is_none());

        assert!(try_parse_image_config_with_params(
            "gemini-3.1-flash-image",
            None,
            None,
            Some("8K"),
        )
        .is_err());
    }

    #[test]
    fn test_detect_mime_from_bytes() {
        assert_eq!(
            detect_mime_from_bytes(b"\x89PNG\r\n\x1a\n\0\0\0"),
            Some("image/png")
        );
        assert_eq!(
            detect_mime_from_bytes(b"\xff\xd8\xff\xe0\0\x10JFIF"),
            Some("image/jpeg")
        );
        assert_eq!(
            detect_mime_from_bytes(b"GIF89a\x01\0\x01\0"),
            Some("image/gif")
        );
        assert_eq!(
            detect_mime_from_bytes(b"RIFF\0\0\0\0WEBPVP8 "),
            Some("image/webp")
        );
        assert_eq!(
            detect_mime_from_bytes(b"%PDF-1.7\n%"),
            Some("application/pdf")
        );
        assert_eq!(detect_mime_from_bytes(b"BM\x3a\0\0\0"), Some("image/bmp"));
        assert_eq!(detect_mime_from_bytes(b"invalid"), None);
    }

    #[test]
    fn test_validate_and_sanitize_inline_data() {
        // 1. Empty data
        assert_eq!(
            validate_and_sanitize_inline_data(Some("image/png"), ""),
            None
        );
        assert_eq!(validate_and_sanitize_inline_data(None, "   "), None);

        // 2. Corrupted short data (like the +A== in the incident)
        assert_eq!(
            validate_and_sanitize_inline_data(Some("image/png"), "+A=="),
            None
        );
        assert_eq!(validate_and_sanitize_inline_data(None, "AQ=="), None);

        // 3. Invalid base64 characters
        assert_eq!(
            validate_and_sanitize_inline_data(Some("image/png"), "not-valid-base64!@#$"),
            None
        );

        // 4. Valid PNG base64 (complete valid 1x1 PNG with IEND)
        let valid_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let res = validate_and_sanitize_inline_data(Some("image/png"), valid_png_b64);
        assert!(res.is_some());
        let (mime, data) = res.unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(data, valid_png_b64);

        // 5. Valid PNG with omitted mime type (should auto-detect from magic bytes)
        let res_no_mime = validate_and_sanitize_inline_data(None, valid_png_b64);
        assert!(res_no_mime.is_some());
        assert_eq!(res_no_mime.unwrap().0, "image/png");

        // 6. Base64 with internal whitespace and newlines (RFC 2045 format, Issue #4106)
        let b64_with_newlines = format!("{}\r\n  {}\n", &valid_png_b64[..40], &valid_png_b64[40..]);
        let res_whitespace =
            validate_and_sanitize_inline_data(Some("image/png"), &b64_with_newlines);
        assert!(res_whitespace.is_some());
        let (mime, clean_data) = res_whitespace.unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(clean_data, valid_png_b64);

        // 7. JPEG with trailing metadata/padding bytes after EOI marker (WeChat mobile/clipboard, Issue #4106)
        let jpeg_with_padding_b64 = "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/2wBDAQkJCQwLDBgNDRgyIRwhMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjL/wAARCAACAAIDASIAAhEBAxEB/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAAAgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1FhByJxFDKBkaEII0KxwRVS0fAkM2JyggkKFhcYGRolJicoKSo0NTY3ODk6Q0RFRkdISUpTVFVWV1hZWmNkZWZnaGlqc3R1dnd4eXqDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uHi4+Tl5ufo6erx8vP09fb3+Pn6/8QAHwEAAwEBAQEBAQEBAQAAAAAAAAECAwQFBgcICQoL/8QAtREAAgECBAQDBAcFBAQAAQJ3AAECAxEEBSExBhJBUQdhcRMiMoEIFEKRobHBCSMzUvAVYnLRChYkNOEl8RcYGRomJygpKjU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6goOEhYaHiImKkpOUlZaXmJmaoqOkpaanqKmqsrO0tba3uLm6wsPExcbHyMnK0tPU1dbX2Nna4uPk5ebn6Onq8vP09fb3+Pn6/9oADAMBAAIRAxEAPwDi6KKK+ZP3E//ZAAAAAA==";
        let res_jpeg = validate_and_sanitize_inline_data(Some("image/jpeg"), jpeg_with_padding_b64);
        assert!(res_jpeg.is_some());
        assert_eq!(res_jpeg.unwrap().0, "image/jpeg");

        // 8. Normalization of image/jpg to image/jpeg
        let res_jpg = validate_and_sanitize_inline_data(Some("image/jpg"), jpeg_with_padding_b64);
        assert!(res_jpg.is_some());
        assert_eq!(res_jpg.unwrap().0, "image/jpeg");

        // 9. BMP transcoding to PNG (Windows clipboard / WeChat desktop, Issue #4106)
        let bmp_b64 = "Qk1GAAAAAAAAADYAAAAoAAAAAgAAAAIAAAABABgAAAAAABAAAADEDgAAxA4AAAAAAAAAAAAAAAD/AAD/AAAAAP8AAP8AAA==";
        let res_bmp = validate_and_sanitize_inline_data(Some("image/bmp"), bmp_b64);
        assert!(res_bmp.is_some());
        let (bmp_mime, bmp_png_b64) = res_bmp.unwrap();
        assert_eq!(bmp_mime, "image/png");
        // Verify output is valid PNG
        use base64::engine::general_purpose::STANDARD;
        use base64::Engine as _;
        let decoded_png = STANDARD.decode(&bmp_png_b64).unwrap();
        assert!(decoded_png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn test_create_gemini_inline_part() {
        let valid_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let valid_part = create_gemini_inline_part(Some("image/png"), valid_png_b64, "Image");
        assert!(valid_part.get("inlineData").is_some());
        assert_eq!(valid_part["inlineData"]["mimeType"], "image/png");

        let bad_part = create_gemini_inline_part(Some("image/png"), "+A==", "Image");
        assert!(bad_part.get("inlineData").is_none());
        assert_eq!(
            bad_part["text"],
            "[Image: invalid or corrupted data omitted]"
        );
    }

    #[test]
    fn test_sanitize_gemini_payload_inline_data() {
        let valid_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let mut payload = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [
                        { "text": "Hello" },
                        { "inlineData": { "mimeType": "image/png", "data": "+A==" } }, // corrupt
                        { "inlineData": { "mimeType": "image/png", "data": "" } },     // empty
                        { "inlineData": { "mimeType": "image/png", "data": valid_png_b64 } } // valid
                    ]
                }
            ]
        });

        let sanitized_count = sanitize_gemini_payload_inline_data(&mut payload);
        assert_eq!(sanitized_count, 2);

        let parts = payload["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0]["text"], "Hello");
        assert_eq!(
            parts[1]["text"],
            "[Image/Data: invalid or corrupted inline payload omitted]"
        );
        assert_eq!(
            parts[2]["text"],
            "[Image/Data: invalid or corrupted inline payload omitted]"
        );
        assert!(parts[3].get("inlineData").is_some());
        assert_eq!(parts[3]["inlineData"]["data"], valid_png_b64);
    }

    #[test]
    fn test_corrupted_image_blacklist_and_purge() {
        clear_corrupted_image_hashes();
        // 使用该测试专属的 2x2 PNG Base64，与其它测试的标准 1x1 PNG 彻底解耦，防止并发污染
        let test_corrupt_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        // 初始状态下合规 PNG 可通过验证
        assert!(
            validate_and_sanitize_inline_data(Some("image/png"), test_corrupt_png_b64).is_some()
        );
        assert!(!is_corrupted_image(test_corrupt_png_b64));

        let mut payload = json!({
            "request": {
                "contents": [
                    {
                        "role": "user",
                        "parts": [
                            { "text": "Can you inspect this UI screenshot?" },
                            { "inlineData": { "mimeType": "image/png", "data": test_corrupt_png_b64 } }
                        ]
                    }
                ]
            }
        });

        // 模拟上游返回 400 Unable to process input image，调用 purge_corrupted_images_from_gemini_payload
        let purged = purge_corrupted_images_from_gemini_payload(&mut payload);
        assert_eq!(purged, 1);

        let parts = payload["request"]["contents"][0]["parts"]
            .as_array()
            .unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["text"], "Can you inspect this UI screenshot?");
        assert_eq!(
            parts[1]["text"],
            "[Image: Corrupted or unprocessable image omitted to recover conversation]"
        );

        // 验证该图片的指纹已经被黑名单记录，直接阻止后续会话历史被该图片反复污染
        assert!(is_corrupted_image(test_corrupt_png_b64));
        assert!(
            validate_and_sanitize_inline_data(Some("image/png"), test_corrupt_png_b64).is_none()
        );

        // 验证在后续轮次中，客户端哪怕重新带入该坏图片，前置清洗也能直接将其降级为占位符
        let mut follow_up_payload = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [
                        { "inlineData": { "mimeType": "image/png", "data": test_corrupt_png_b64 } }
                    ]
                }
            ]
        });
        let sanitized = sanitize_gemini_payload_inline_data(&mut follow_up_payload);
        assert_eq!(sanitized, 1);
        assert_eq!(
            follow_up_payload["contents"][0]["parts"][0]["text"],
            "[Image/Data: invalid or corrupted inline payload omitted]"
        );

        // 测试多图场景 (Review 建议 #1): 多图时全部降级为占位符自愈，但不计入全局黑名单，避免误杀正常图片
        clear_corrupted_image_hashes();
        let multi_img_a = "multi_img_a_base64_data_12345";
        let multi_img_b = "multi_img_b_base64_data_67890";
        let mut multi_payload = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [
                        { "inlineData": { "mimeType": "image/png", "data": multi_img_a } },
                        { "inline_data": { "mime_type": "image/jpeg", "data": multi_img_b } }
                    ]
                }
            ]
        });
        let multi_purged = purge_corrupted_images_from_gemini_payload(&mut multi_payload);
        assert_eq!(multi_purged, 2);
        // 关键断言：多图场景绝不拉黑任何图片，防止健康图片被误杀
        assert!(!is_corrupted_image(multi_img_a));
        assert!(!is_corrupted_image(multi_img_b));

        // 测试 system_instruction 下划线与 request 嵌套场景 (Review 建议 #3)
        let sys_img = "sys_instruction_img_base64";
        let mut sys_payload = json!({
            "request": {
                "system_instruction": {
                    "parts": [
                        { "inlineData": { "mimeType": "image/png", "data": sys_img } }
                    ]
                },
                "contents": []
            }
        });
        let sys_purged = purge_corrupted_images_from_gemini_payload(&mut sys_payload);
        assert_eq!(sys_purged, 1);
        assert_eq!(
            sys_payload["request"]["system_instruction"]["parts"][0]["text"],
            "[Image: Corrupted or unprocessable image omitted to recover conversation]"
        );

        // 测试零图像场景 (Review 建议 #4): 0 张图时直接返回 0
        let mut text_only_payload = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{ "text": "pure text prompt" }]
                }
            ]
        });
        assert_eq!(
            purge_corrupted_images_from_gemini_payload(&mut text_only_payload),
            0
        );

        // 测试完成后清理，保障全局测试套件纯净
        clear_corrupted_image_hashes();
    }

    #[test]
    fn test_image_blacklist_fifo_eviction() {
        let mut list = ImageBlacklist::new(3);
        list.insert("hash_1".to_string());
        list.insert("hash_2".to_string());
        list.insert("hash_3".to_string());
        assert_eq!(list.len(), 3);
        assert!(list.contains("hash_1"));
        assert!(list.contains("hash_2"));
        assert!(list.contains("hash_3"));

        // 插入第 4 个元素，验证按 FIFO 淘汰最旧的 hash_1 (Review 建议 #2)
        list.insert("hash_4".to_string());
        assert_eq!(list.len(), 3);
        assert!(!list.contains("hash_1"), "最旧条目应被逐项淘汰");
        assert!(list.contains("hash_2"));
        assert!(list.contains("hash_3"));
        assert!(list.contains("hash_4"));

        // 插入重复条目不改变容量与顺序
        list.insert("hash_2".to_string());
        assert_eq!(list.len(), 3);
    }
}

/// [FIX] Parse markdown base64 images from text and split into Gemini parts
/// This prevents base64 reflection bloat where generated images are sent back as huge text strings
pub fn parse_markdown_images_to_parts(text: &str) -> Vec<Value> {
    let mut parts = Vec::new();
    // Match ![...](data:image/...;base64,...)
    if let Ok(re) =
        regex::Regex::new(r"!\[.*?\]\(data:(image/[^;]+);base64,([a-zA-Z0-9+/=\r\n\t ]+)\)")
    {
        let mut last_match = 0;

        for cap in re.captures_iter(text) {
            let m = cap.get(0).unwrap();

            // Add preceding text
            if m.start() > last_match {
                let preceding = &text[last_match..m.start()];
                if !preceding.trim().is_empty() {
                    parts.push(json!({"text": preceding}));
                }
            }

            // Add inlineData image
            let mime = cap.get(1).unwrap().as_str();
            let b64 = cap.get(2).unwrap().as_str();
            let part = create_gemini_inline_part(Some(mime), b64, "Markdown Image");
            parts.push(part);

            last_match = m.end();
        }

        // Add remaining text
        if last_match < text.len() {
            let remaining = &text[last_match..];
            if !remaining.trim().is_empty() {
                parts.push(json!({"text": remaining}));
            }
        }

        if parts.is_empty() && !text.trim().is_empty() {
            parts.push(json!({"text": text}));
        }

        return parts;
    }

    if !text.trim().is_empty() {
        parts.push(json!({"text": text}));
    }

    parts
}

/// 严格受支持的常见图片 MIME 白名单（Gemini 官方原生兼容），
/// 坚决排除非图片格式（音频、视频、PDF、文档、二进制文件等），避免上游报 400 不兼容。
pub const SUPPORTED_TOOL_IMAGE_MIMES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/jpg",
    "image/webp",
    "image/gif",
    "image/bmp",
];

#[inline]
pub fn is_supported_tool_image_mime(mime: &str) -> bool {
    let lower = mime.trim().to_ascii_lowercase();
    SUPPORTED_TOOL_IMAGE_MIMES.contains(&lower.as_str())
}

/// 智能解析并提取工具输出中的多模态图像数据（全协议共享：OpenAI / Claude / Gemini / Responses）。
/// 支持：
/// 1. Markdown 格式图片：`![alt](data:image/...;base64,...)`
/// 2. 文本中内嵌或直接传递的独立完整 Data URL：`data:image/...;base64,...`
/// 3. JSON 格式工具输出中的图片字段：`{"image": "data:image/...", ...}` 或 `{"screenshot": "...", ...}`
///
/// 安全约束：
/// - 仅严格识别并放行常见白名单图片格式（png, jpeg, webp, gif）；
/// - 对齐官方原生 IDE：纯文本输出、终端 stdout 与代码片段 100% 保持原始透传，坚决杜绝在普通文本中进行模糊切词；
/// - 只有显式 JSON 字段、独立完整 Data URL 或标准 Markdown 图片语法才允许提取，且必须通过 Magic Bytes 文件头验证；
/// - 自动将提取出的 Base64 图像转化为规范的 Gemini `inlineData` part，追加到 `extra_parts` 中；
/// - 将原工具响应字符串中冗长庞大的 Base64 替换为精炼的摘要标记（如 `[Image: forwarded to visual input (image/png)]`），
///   既避免了 `functionResponse` JSON 负载膨胀，又让底层视觉模型能够原汁原味地进行视觉感知。
pub fn extract_multimodal_from_tool_text(raw_text: &str, extra_parts: &mut Vec<Value>) -> String {
    if !raw_text.contains("data:image/") {
        return raw_text.to_string();
    }

    // 1. 如果 raw_text 是 JSON 字符串，尝试解析并提取其中的图片字段
    if let Ok(mut val) = serde_json::from_str::<Value>(raw_text) {
        let mut extracted_any = false;
        if let Some(obj) = val.as_object_mut() {
            let candidate_keys = ["image", "screenshot", "data", "image_url", "picture"];
            for key in candidate_keys {
                if let Some(v) = obj.get_mut(key) {
                    if let Some(s) = v.as_str() {
                        if s.starts_with("data:image/") {
                            if let Some(pos) = s.find(',') {
                                let mime_part = &s[5..pos];
                                let mime_type = mime_part.split(';').next().unwrap_or("image/png");
                                // 严格限制：只允许白名单中的常见图片格式，排除任何音频、文档或非标图片
                                if is_supported_tool_image_mime(mime_type) {
                                    let b64_data = &s[pos + 1..];
                                    if let Some((valid_mime, valid_b64)) =
                                        validate_and_sanitize_inline_data(Some(mime_type), b64_data)
                                    {
                                        extra_parts.push(create_gemini_inline_part(
                                            Some(&valid_mime),
                                            &valid_b64,
                                            "Tool Result Image",
                                        ));
                                        *v = json!(format!(
                                            "[Image: forwarded to visual input ({})]",
                                            valid_mime
                                        ));
                                        extracted_any = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if extracted_any {
            return val.to_string();
        }
    }

    // 2. 如果整段文本本身就是一个独立的 Data URL：data:image/png;base64,...
    let trimmed = raw_text.trim();
    if trimmed.starts_with("data:image/") {
        if let Some(pos) = trimmed.find(',') {
            let mime_part = &trimmed[5..pos];
            let mime_type = mime_part.split(';').next().unwrap_or("image/png");
            if is_supported_tool_image_mime(mime_type) {
                let b64_data = &trimmed[pos + 1..];
                if let Some((valid_mime, valid_b64)) =
                    validate_and_sanitize_inline_data(Some(mime_type), b64_data)
                {
                    extra_parts.push(create_gemini_inline_part(
                        Some(&valid_mime),
                        &valid_b64,
                        "Tool Result Image",
                    ));
                    return format!("[Image: forwarded to visual input ({})]", valid_mime);
                }
            }
        }
    }

    // 3. 严格检测 Markdown 图片语法：![alt](data:image/...;base64,...)
    // 只有明确采用 Markdown 图片语法的结构才允许解构提取，绝不从普通文本/终端输出中模糊切词匹配
    if let Ok(re) =
        regex::Regex::new(r"!\[.*?\]\(data:(image/[^;]+);base64,([a-zA-Z0-9+/=\r\n\t ]+)\)")
    {
        let mut clean_text = String::new();
        let mut last_match = 0;
        let mut found_image = false;

        for cap in re.captures_iter(raw_text) {
            let m = cap.get(0).unwrap();
            let mime_type = cap.get(1).unwrap().as_str();
            let b64_data = cap.get(2).unwrap().as_str();

            if is_supported_tool_image_mime(mime_type) {
                if let Some((valid_mime, valid_b64)) =
                    validate_and_sanitize_inline_data(Some(mime_type), b64_data)
                {
                    clean_text.push_str(&raw_text[last_match..m.start()]);
                    extra_parts.push(create_gemini_inline_part(
                        Some(&valid_mime),
                        &valid_b64,
                        "Tool Result Image",
                    ));
                    clean_text.push_str(&format!(
                        "[Image: forwarded to visual input ({})]",
                        valid_mime
                    ));
                    last_match = m.end();
                    found_image = true;
                }
            }
        }

        if found_image {
            clean_text.push_str(&raw_text[last_match..]);
            return clean_text;
        }
    }

    // 4. 普通纯文本（代码、日志、测试数据等）：对齐官方原生，100% 原始透传，绝不破坏文本内容
    raw_text.to_string()
}

/// Detect common MIME types from magic bytes
pub fn detect_mime_from_bytes(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"BM") {
        Some("image/bmp")
    } else if bytes.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else if bytes.len() >= 12
        && (&bytes[4..12] == b"ftypheic"
            || &bytes[4..12] == b"ftypmif1"
            || &bytes[4..12] == b"ftypheix")
    {
        Some("image/heic")
    } else {
        None
    }
}

/// Validates and sanitizes inline base64 data (images/documents) for Gemini upstream.
/// Returns `Some((mime_type, sanitized_b64))` if valid, or `None` if corrupt/empty/too small.
pub fn validate_and_sanitize_inline_data(
    mime_type: Option<&str>,
    b64_data: &str,
) -> Option<(String, String)> {
    let clean_b64 = b64_data.trim();
    if clean_b64.is_empty() {
        return None;
    }

    // Strip internal ASCII whitespace (e.g. RFC 2045 MIME newlines \r\n, spaces, tabs)
    let has_internal_whitespace = clean_b64.bytes().any(|b| b.is_ascii_whitespace());
    let sanitized_b64 = if has_internal_whitespace {
        let mut s = String::with_capacity(clean_b64.len());
        for b in clean_b64.bytes() {
            if !b.is_ascii_whitespace() {
                s.push(b as char);
            }
        }
        std::borrow::Cow::Owned(s)
    } else {
        std::borrow::Cow::Borrowed(clean_b64)
    };

    // 优先检查坏图片黑名单：若已被上游判定为 Unable to process input image，直接拦截防御
    if is_corrupted_image(&sanitized_b64) {
        tracing::warn!(
            "[Image-Defense] Rejected known corrupted image by SHA-256 fingerprint (len: {})",
            sanitized_b64.len()
        );
        return None;
    }

    use base64::{engine::general_purpose::STANDARD, Engine as _};

    // Try decoding base64 to check validity and magic bytes
    let decoded_bytes = match STANDARD.decode(sanitized_b64.as_bytes()) {
        Ok(bytes) => bytes,
        Err(_) => {
            use base64::engine::general_purpose::URL_SAFE;
            match URL_SAFE.decode(sanitized_b64.as_bytes()) {
                Ok(bytes) => bytes,
                Err(_) => return None,
            }
        }
    };

    if decoded_bytes.is_empty() {
        return None;
    }

    let declared_mime = mime_type.map(str::trim).filter(|m| !m.is_empty());

    let is_audio_or_video = declared_mime
        .map(|m| m.starts_with("video/") || m.starts_with("audio/"))
        .unwrap_or(false);

    if !is_audio_or_video {
        // For images/documents, require at least 8 decoded bytes and 8 base64 chars
        if sanitized_b64.len() < 8 || decoded_bytes.len() < 8 {
            return None;
        }
    }

    // Detect MIME from magic bytes if possible
    let inferred_mime = detect_mime_from_bytes(&decoded_bytes);

    // Enforce image magic bytes & structural integrity verification:
    // If MIME is declared as image/*, or if no MIME was declared,
    // the decoded bytes MUST match a known image magic signature (PNG, JPEG, GIF, WEBP, HEIC, BMP)
    // AND must satisfy structural completeness constraints (e.g. PNG IEND block, JPEG EOI marker, minimum size).
    // Arbitrary text, truncated fragments (e.g. 21-byte broken PNGs), or corrupted payloads must be rejected!
    let mut final_mime = match (declared_mime, inferred_mime) {
        // Image format: magic bytes MUST be detected and confirm it is an image
        (Some(m), Some(inferred)) if m.starts_with("image/") => {
            if inferred.starts_with("image/") {
                inferred.to_string()
            } else {
                return None;
            }
        }
        (Some(m), None) if m.starts_with("image/") => {
            // Declared as image, but magic bytes check failed (corrupted or fake image data!)
            return None;
        }
        // PDF document: magic bytes must match %PDF-
        (Some(m), Some(inferred)) if m == "application/pdf" => {
            if inferred == "application/pdf" {
                "application/pdf".to_string()
            } else {
                return None;
            }
        }
        (Some(m), None) if m == "application/pdf" => {
            return None;
        }
        // Audio / Video or other application payloads
        (Some(m), _) if is_audio_or_video || m.starts_with("application/") => m.to_string(),
        // No declared MIME, but magic bytes detected
        (None, Some(inferred)) => inferred.to_string(),
        _ => return None,
    };

    if final_mime == "image/jpg" {
        final_mime = "image/jpeg".to_string();
    }

    // Deep structural completeness & truncation defense for raster images:
    // Prevent truncated header-only fragments (like a 21-byte cut PNG) from penetrating upstream.
    if final_mime.starts_with("image/") {
        let len = decoded_bytes.len();
        match final_mime.as_str() {
            "image/png" => {
                // A valid 1x1 minimal PNG is at least 67 bytes, and MUST terminate with an IEND chunk (b"IEND\xae\x42\x60\x82").
                // Require at least 50 bytes and ensure b"IEND" chunk marker exists.
                // Trailing ancillary chunks or metadata padding may follow IEND.
                if len < 50 || !decoded_bytes.windows(4).any(|w| w == b"IEND") {
                    tracing::debug!(
                        "[Image-Defense] Rejected truncated or malformed PNG (len: {}, missing IEND chunk)",
                        len
                    );
                    return None;
                }
            }
            "image/jpeg" => {
                // A valid minimal JPEG is at least 64 bytes and MUST terminate with EOI marker \xff\xd9.
                // Mobile cameras (iOS/Android) and WeChat frequently append trailing metadata or null padding bytes after \xff\xd9.
                if len < 64 || !decoded_bytes.windows(2).any(|w| w == b"\xff\xd9") {
                    tracing::debug!(
                        "[Image-Defense] Rejected truncated or malformed JPEG (len: {}, missing EOI marker \\xff\\xd9)",
                        len
                    );
                    return None;
                }
            }
            "image/gif" => {
                // A valid GIF is at least 32 bytes and ends with trailer byte 0x3b ';'.
                // Check if trailer byte exists near the end (allowing trailing padding).
                if len < 32 || !decoded_bytes.iter().rev().take(64).any(|&b| b == 0x3b) {
                    tracing::debug!(
                        "[Image-Defense] Rejected truncated or malformed GIF (len: {}, missing trailer 0x3b)",
                        len
                    );
                    return None;
                }
            }
            "image/webp" => {
                // A valid WEBP must be at least 30 bytes
                if len < 30 {
                    tracing::debug!(
                        "[Image-Defense] Rejected truncated WEBP (len: {} < 30)",
                        len
                    );
                    return None;
                }
            }
            "image/heic" => {
                if len < 64 {
                    tracing::debug!(
                        "[Image-Defense] Rejected truncated HEIC (len: {} < 64)",
                        len
                    );
                    return None;
                }
            }
            "image/bmp" => {
                // Transcode BMP to PNG for upstream Gemini compatibility
                if len < 54 {
                    tracing::debug!("[Image-Defense] Rejected truncated BMP (len: {} < 54)", len);
                    return None;
                }
                match image::load_from_memory_with_format(&decoded_bytes, image::ImageFormat::Bmp) {
                    Ok(img) => {
                        let mut png_buf = Vec::new();
                        if img
                            .write_to(
                                &mut std::io::Cursor::new(&mut png_buf),
                                image::ImageFormat::Png,
                            )
                            .is_ok()
                        {
                            let converted_b64 = STANDARD.encode(&png_buf);
                            return Some(("image/png".to_string(), converted_b64));
                        } else {
                            tracing::warn!("[Image-Defense] Failed to transcode BMP to PNG");
                            return None;
                        }
                    }
                    Err(e) => {
                        tracing::warn!("[Image-Defense] Failed to decode BMP image: {}", e);
                        return None;
                    }
                }
            }
            _ => {}
        }
    }

    Some((final_mime, sanitized_b64.into_owned()))
}

pub const MAX_LOCAL_MEDIA_BYTES: usize = 20 * 1024 * 1024;

/// Normalize a `file://` URI (including `file://localhost/...`) into a local path string.
pub(crate) fn strip_file_scheme(src: &str) -> String {
    let rest = src
        .strip_prefix("file://localhost")
        .or_else(|| src.strip_prefix("file://"))
        .unwrap_or(src);

    #[cfg(target_os = "windows")]
    {
        rest.trim_start_matches('/').replace('/', "\\")
    }
    #[cfg(not(target_os = "windows"))]
    {
        rest.to_string()
    }
}

/// Read a local regular file with a strict pre-read metadata and bounded-read cap.
pub(crate) fn read_bounded_local_file(path: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;

    let meta = std::fs::metadata(path).map_err(|e| format!("metadata failed: {e}"))?;
    if !meta.is_file() {
        return Err("target is not a regular file".to_string());
    }
    if meta.len() == 0 {
        return Err("file is empty".to_string());
    }
    if meta.len() > max_bytes as u64 {
        return Err(format!(
            "file exceeds max size ({} > {} bytes)",
            meta.len(),
            max_bytes
        ));
    }

    let file = std::fs::File::open(path).map_err(|e| format!("open failed: {e}"))?;
    let mut buf = Vec::with_capacity(meta.len().min(max_bytes as u64) as usize);
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read failed: {e}"))?;

    if buf.is_empty() || buf.len() > max_bytes {
        return Err(format!("read size out of bounds: {} bytes", buf.len()));
    }

    Ok(buf)
}

/// Helper to create a Gemini inlineData part or fallback text if invalid
pub fn create_gemini_inline_part(
    mime_type: Option<&str>,
    b64_data: &str,
    fallback_label: &str,
) -> Value {
    if let Some((valid_mime, valid_data)) = validate_and_sanitize_inline_data(mime_type, b64_data) {
        json!({
            "inlineData": {
                "mimeType": valid_mime,
                "data": valid_data
            }
        })
    } else {
        tracing::warn!(
            "[Image-Defense] Omitted invalid or corrupt base64 data (len: {}, mime: {:?})",
            b64_data.len(),
            mime_type
        );
        json!({
            "text": format!("[{}: invalid or corrupted data omitted]", fallback_label)
        })
    }
}

/// Sanitizes any inlineData in an entire Gemini JSON request payload in-place.
/// Replaces invalid inlineData / inline_data parts with placeholder text parts.
pub fn sanitize_gemini_payload_inline_data(body: &mut Value) -> usize {
    let mut total_sanitized = 0;

    let mut sanitize_parts = |parts: &mut Vec<Value>| {
        for part in parts.iter_mut() {
            if let Some(obj) = part.as_object_mut() {
                let inline_key = if obj.contains_key("inlineData") {
                    Some("inlineData")
                } else if obj.contains_key("inline_data") {
                    Some("inline_data")
                } else {
                    None
                };

                if let Some(key) = inline_key {
                    let inline_obj = obj.get(key).and_then(Value::as_object);
                    let mime = inline_obj
                        .and_then(|o| o.get("mimeType").or_else(|| o.get("mime_type")))
                        .and_then(Value::as_str);
                    let data = inline_obj
                        .and_then(|o| o.get("data"))
                        .and_then(Value::as_str)
                        .unwrap_or_default();

                    if let Some((valid_mime, valid_data)) =
                        validate_and_sanitize_inline_data(mime, data)
                    {
                        // Ensure mimeType and data are normalized
                        obj.insert(
                            "inlineData".to_string(),
                            json!({
                                "mimeType": valid_mime,
                                "data": valid_data
                            }),
                        );
                        if key == "inline_data" {
                            obj.remove("inline_data");
                        }
                    } else {
                        total_sanitized += 1;
                        tracing::warn!(
                            "[Payload-Defense] Sanitized invalid inlineData part (len: {}, mime: {:?}) into text placeholder",
                            data.len(),
                            mime
                        );
                        *part = json!({
                            "text": "[Image/Data: invalid or corrupted inline payload omitted]"
                        });
                    }
                }
            }
        }
    };

    let root = if body.get("request").is_some() {
        body.get_mut("request").unwrap()
    } else {
        body
    };

    if let Some(contents) = root.get_mut("contents").and_then(Value::as_array_mut) {
        for content in contents.iter_mut() {
            if let Some(parts) = content.get_mut("parts").and_then(Value::as_array_mut) {
                sanitize_parts(parts);
            }
        }
    }

    let sys_node = if root.get("systemInstruction").is_some() {
        root.get_mut("systemInstruction")
    } else {
        root.get_mut("system_instruction")
    };
    if let Some(sys) = sys_node.and_then(Value::as_object_mut) {
        if let Some(parts) = sys.get_mut("parts").and_then(Value::as_array_mut) {
            sanitize_parts(parts);
        }
    }

    total_sanitized
}

/// 遍历 Gemini JSON payload 中所有 inlineData/inline_data 并将其替换为文本占位符。
/// - 当请求中仅有 1 张图片时，确认为损坏源并记录其指纹到全局黑名单进行持久免疫；
/// - 当请求中包含多张图片时，为自愈当前轮次全部替换为占位文本，但跳过全局黑名单以防止误杀正常图片；
/// - 统一兼容根节点包装 (`request`) 以及 `systemInstruction` / `system_instruction` 命名。
///
/// 返回被降级替换的图像数量。
pub fn purge_corrupted_images_from_gemini_payload(body: &mut Value) -> usize {
    let root = if body.get("request").is_some() {
        body.get_mut("request").unwrap()
    } else {
        body
    };

    // 1. 扫描并收集所有 inline 图像 Base64 数据
    let mut image_data_list = Vec::new();

    let mut collect_images = |parts: &[Value]| {
        for part in parts {
            if let Some(obj) = part.as_object() {
                let inline_obj = obj
                    .get("inlineData")
                    .or_else(|| obj.get("inline_data"))
                    .and_then(Value::as_object);
                if let Some(inline) = inline_obj {
                    let data = inline
                        .get("data")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !data.is_empty() {
                        image_data_list.push(data.to_string());
                    }
                }
            }
        }
    };

    if let Some(contents) = root.get("contents").and_then(Value::as_array) {
        for content in contents {
            if let Some(parts) = content.get("parts").and_then(Value::as_array) {
                collect_images(parts);
            }
        }
    }
    let sys_node = root
        .get("systemInstruction")
        .or_else(|| root.get("system_instruction"));
    if let Some(sys) = sys_node.and_then(Value::as_object) {
        if let Some(parts) = sys.get("parts").and_then(Value::as_array) {
            collect_images(parts);
        }
    }

    let total_images = image_data_list.len();
    if total_images == 0 {
        return 0;
    }

    // 2. 根据单图 vs 多图策略判定是否写入全局持久黑名单 (Review 建议 #1)
    if total_images == 1 {
        // 单图场景：100% 确认该图片为上游解码失败源，记录全局黑名单安全可靠
        record_corrupted_image_hash(&image_data_list[0]);
        tracing::warn!(
            "[Image-Defense] Single-image request encountered 400. Purged to placeholder and recorded hash to blacklist."
        );
    } else {
        // 多图场景：上游 400 无法指明具体哪张图片损坏。
        // 为保障当前轮次自愈恢复，全部降级为占位符；但不将所有哈希写入全局黑名单，避免健康图片被误杀
        tracing::warn!(
            "[Image-Defense] Multi-image request encountered 400 (count: {}). Purged all to placeholders for in-place recovery, but skipped global blacklisting to avoid false positives.",
            total_images
        );
    }

    // 3. 将所有 inlineData/inline_data 替换为文本占位符
    let mut total_purged = 0;
    let mut purge_parts = |parts: &mut Vec<Value>| {
        for part in parts.iter_mut() {
            if let Some(obj) = part.as_object_mut() {
                let has_inline = obj.contains_key("inlineData") || obj.contains_key("inline_data");
                if has_inline {
                    total_purged += 1;
                    *part = json!({
                        "text": "[Image: Corrupted or unprocessable image omitted to recover conversation]"
                    });
                }
            }
        }
    };

    if let Some(contents) = root.get_mut("contents").and_then(Value::as_array_mut) {
        for content in contents.iter_mut() {
            if let Some(parts) = content.get_mut("parts").and_then(Value::as_array_mut) {
                purge_parts(parts);
            }
        }
    }
    let sys_node_mut = if root.get("systemInstruction").is_some() {
        root.get_mut("systemInstruction")
    } else {
        root.get_mut("system_instruction")
    };
    if let Some(sys) = sys_node_mut.and_then(Value::as_object_mut) {
        if let Some(parts) = sys.get_mut("parts").and_then(Value::as_array_mut) {
            purge_parts(parts);
        }
    }

    total_purged
}

/// Check if two model strings are compatible (same family)
pub fn is_model_compatible(cached: &str, target: &str) -> bool {
    let c = cached.to_lowercase();
    let t = target.to_lowercase();

    if c == t {
        return true;
    }

    // Claude 全系列通用兼容：凡是同属 Claude 家族模型，直接判定签名兼容（面向未来任何 Claude 5/新模型及变体）
    if c.contains("claude") && t.contains("claude") {
        return true;
    }

    // Gemini models: strict family match required for signatures
    if c.contains("gemini-1.5-pro") && t.contains("gemini-1.5-pro") {
        return true;
    }
    if c.contains("gemini-1.5-flash") && t.contains("gemini-1.5-flash") {
        return true;
    }
    if c.contains("gemini-2.0-flash") && t.contains("gemini-2.0-flash") {
        return true;
    }
    if c.contains("gemini-2.0-pro") && t.contains("gemini-2.0-pro") {
        return true;
    }
    if c.contains("gemini-3") && t.contains("gemini-3") {
        let c_flash = c.contains("flash");
        let t_flash = t.contains("flash");
        let c_pro = c.contains("pro");
        let t_pro = t.contains("pro");
        if c_flash == t_flash && c_pro == t_pro {
            return true;
        }
        if c_flash && t_flash {
            return true;
        }
        if c_pro && t_pro {
            return true;
        }
    }
    if c.contains("gemini-3.7") && t.contains("gemini-3.7") {
        return true;
    }

    false
}

/// 根据邮箱与消费级轨道状态解析官方客户端指纹，返回 `(userAgent, ideType)`。
///
/// 消费级轨道（含 `@gmail.com` / `@googlemail.com` 或 `aicode-consumers`）返回
/// `("antigravity", "ANTIGRAVITY")`；企业 / GCP 账号返回 `("jetski", "JETSKI")`。
pub fn resolve_official_fingerprint_for_account(
    email: &str,
    consumer_track: bool,
) -> (&'static str, &'static str) {
    if consumer_track {
        return ("antigravity", "ANTIGRAVITY");
    }
    let normalized = email.trim().to_ascii_lowercase();
    if normalized.is_empty()
        || normalized.ends_with("@gmail.com")
        || normalized.ends_with("@googlemail.com")
    {
        ("antigravity", "ANTIGRAVITY")
    } else {
        ("jetski", "JETSKI")
    }
}

/// 解析官方客户端指纹，返回 `(userAgent, ideType)`。
///
/// 官方 Go Worker 中**企业 / GCP 账号**（非 `@gmail.com` / `@googlemail.com` 邮箱）
/// 使用 `jetski` 指纹，其余使用 `antigravity`。
///
/// **三个适配器必须共用本函数** —— 否则同一账号经不同协议入口会产出不同指纹。
/// 历史缺陷：jetski 仿真只实现在 Gemini 路径，Claude / OpenAI 路径硬编码
/// `"antigravity"`，导致企业账号发生指纹漂移。
pub fn resolve_official_fingerprint(
    token: Option<&crate::proxy::token_manager::ProxyToken>,
) -> (&'static str, &'static str) {
    let is_enterprise = token
        .map(|t| !t.email.ends_with("@gmail.com") && !t.email.ends_with("@googlemail.com"))
        .unwrap_or(false);
    if is_enterprise {
        ("jetski", "JETSKI")
    } else {
        ("antigravity", "ANTIGRAVITY")
    }
}

/// 构造官方形态的 requestId：`agent/{conversationId}/{unixMs}/{trajectoryId}/{step}`。
///
/// 官方样本（3 份报文逐字核对），例如：
///
/// ```text
/// agent/a89a2006-72b4-470d-8282-3f1e4c88dc29/1790410048596/d3a2e3d2-21f9-411b-967f-53811898c2cd/14
/// ```
///
/// **第 2 段 `unixMs` 每次请求都不同 → 天然的幂等隔离**，避免重试命中上一次的
/// 429 / 旧缓存。历史缺陷：Claude 路径曾用 `agent/antigravity/{session[:8]}/{count}`，
/// **不含时间戳** —— 同一会话同一轮次重试会拿到完全相同的 ID。
///
/// **三适配器必须共用本函数** —— 否则同一对话经不同入口会产出不同 ID 形态。
///
/// ## 与 `session_id` 的关系（重要）
///
/// 本函数**只读 `session_id`，绝不写它**，也**不影响**它的唯一性：
/// 防主子 agent 并发串话的机制是 `thinking_store::SessionScope`：
/// 思维库、签名缓存和上游 `sessionId` 走带内容锚点的 `store_key`；
/// 账号粘性只走 `affinity_key`（有稳定会话身份时不含锚点）。
/// 出站 requestId 与这两条键是独立通路（全仓无任何代码从 requestId 反推 session）。
///
/// 会话段使用 `session_id` 的**单向哈希派生**而非原文：
/// - 同一会话稳定（贴近官方 conversationId 语义）；
/// - 不把网关内部 blended session_id 的原文暴露给上游；
/// - 不同 agent / 会话的 session_id 不同 → 派生值不同，隔离性保持。
pub fn build_official_request_id(session_id: &str, step: u64) -> String {
    let ts = chrono::Utc::now().timestamp_millis();
    let sanitized = crate::proxy::thinking_store::sanitize_session_id(session_id);
    let conversation = if sanitized.is_empty() {
        uuid::Uuid::new_v4().to_string()
    } else {
        let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
        sha2::Digest::update(&mut hasher, sanitized.as_bytes());
        let digest = sha2::Digest::finalize(hasher);
        let hex = format!("{:x}", digest);
        hex[..16].to_string()
    };
    // 轨迹段每请求唯一，与 unixMs 共同保证幂等隔离
    let trajectory = &uuid::Uuid::new_v4().simple().to_string()[..8];
    format!("agent/{}/{}/{}/{}", conversation, ts, trajectory, step)
}

/// [JEIKCODE SYNTHETIC USER REMINDER]
/// 将对话中途动态插入的系统消息就地包装为 `<system-reminder>` 标签块。
/// 提示词采用英文，明确告知模型：本内容为系统层注入的背景提醒，并非本轮用户输入，
/// 从而保证用户原始 query 完整透传，同时全局顶层 systemInstruction 保持绝对冻结以稳定 KV Cache。
pub fn wrap_in_system_reminder(content: &str) -> String {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with("<system-reminder>") && trimmed.ends_with("</system-reminder>") {
        return trimmed.to_string();
    }
    format!(
        "<system-reminder>\nBefore the user's request for this turn, the system provides the following reminder for your awareness. Please note that this is from prior system messages, not spoken by the user:\n{}\n</system-reminder>",
        trimmed
    )
}

/// [DEFENSE] 报文结构保底文本。只补一个惰性标点，不引导模型进入分析或改代码，防止破坏 AI Agent 确认状态机 (Fixes #3629)。
pub const TRANSIT_DEFENSE_FALLBACK_TEXT: &str = ".";

/// [DEFENSE] 通用中转报文保底防御节点（协议无关性）
/// 确保发给 Google Gemini 的报文末尾轮次严格符合规范：
/// 1. 自动兼容平铺 payload 或包含 "request" 包装的 payload；
/// 2. 若 contents 为空，追加 {"role": "user", "parts": [{"text": TRANSIT_DEFENSE_FALLBACK_TEXT}]}；
/// 3. 若末尾轮次为 "model"（缺失用户轮次）：【谷歌新规则报文变动，允许最后一轮是 model，暂时废弃末尾追加 user 垫片】；
/// 4. 若末尾轮次为 "user" 且其 parts 为空、或仅含有空文本 / "(no content)" / "·" 且无工具/图片，规范化填充为 [{"text": TRANSIT_DEFENSE_FALLBACK_TEXT}]；
/// 5. 修复中间轮次中 parts 为空的情况，防止 Google 返回 400 "parts must not be empty"。
pub fn ensure_gemini_payload_ends_with_user(body: &mut Value) -> bool {
    let contents = if let Some(contents) = body
        .get_mut("request")
        .and_then(|r| r.get_mut("contents"))
        .and_then(|c| c.as_array_mut())
    {
        contents
    } else if let Some(contents) = body.get_mut("contents").and_then(|c| c.as_array_mut()) {
        contents
    } else {
        return false;
    };

    let mut modified = false;

    // 防御 1: contents 整体为空
    if contents.is_empty() {
        tracing::warn!("[Defense] Gemini contents array is empty, appending fallback user turn");
        contents.push(json!({
            "role": "user",
            "parts": [{ "text": TRANSIT_DEFENSE_FALLBACK_TEXT }]
        }));
        return true;
    }

    // 防御 2: 修复历史/中间轮次中可能存在的 parts 为空
    let total_turns = contents.len();
    for (idx, turn) in contents.iter_mut().enumerate() {
        let is_model = turn
            .get("role")
            .and_then(|r| r.as_str())
            .map(|r| r == "model" || r == "assistant")
            .unwrap_or(false);
        // 如果是末尾的 model 轮且 parts 为空，留给防御 3 进行尾部清理/移除，不在此处填入伪正文
        if is_model && idx == total_turns - 1 {
            continue;
        }
        if let Some(parts) = turn.get_mut("parts").and_then(|p| p.as_array_mut()) {
            if parts.is_empty() {
                modified = true;
                if is_model {
                    parts.push(json!({ "text": "..." }));
                } else {
                    parts.push(json!({ "text": TRANSIT_DEFENSE_FALLBACK_TEXT }));
                }
            }
        }
    }

    // 防御 3: 检查末尾轮次。
    // Google Gemini 上游严格禁止请求以普通 model/assistant 轮次收尾（上游会直接抛出 400 "Requests ending with a model turn are not supported"）。
    // 【工具回执特例】：唯一被 Google 上游接受的以 model 结尾的情形，是包含 functionResponse 的工具回执轮次。
    // 为兼顾 AI 编码代理（如 Cline/OpenCode/Pi Agent/Claude Code）的人机交互状态机 (Fixes #3629)，
    // 同时杜绝会话因缺失用户轮次被上游 400 截断 (Fixes #3716)：
    // 1. 若末尾 model 轮次包含 functionResponse：为官方合法回执形态，绝对不追加 user 垫片，完整保留工具交互状态；
    // 2. 若末尾 model 轮次为空（parts 为空或仅含空文本/空白字符/"..."）：说明客户端在流异常中断后发起了空的续步，
    //    直接剥离该空 model 尾轮（pop），使会话自然恢复以前一轮（通常为 user 轮）结尾；
    // 3. 若末尾 model 轮次包含实质内容（正文文本/前缀 prefill 等）：Google 上游无法直接作为提示词结尾，
    //    必须追加中性合规的 user 兜底轮（TRANSIT_DEFENSE_FALLBACK_TEXT），防止触发 400 INVALID_ARGUMENT。
    if let Some(last_turn) = contents.last() {
        let role = last_turn.get("role").and_then(|r| r.as_str()).unwrap_or("");
        if role == "model" || role == "assistant" {
            let has_fr = last_turn
                .get("parts")
                .and_then(|p| p.as_array())
                .map_or(false, |parts| {
                    parts.iter().any(|p| p.get("functionResponse").is_some())
                });

            if has_fr {
                // 1. 工具回执合法结尾：允许保留，绝不追加 user 垫片 (Fixes #3629)
            } else {
                let is_empty_turn =
                    last_turn
                        .get("parts")
                        .and_then(|p| p.as_array())
                        .map_or(true, |parts| {
                            parts.is_empty()
                                || parts.iter().all(|part| {
                                    if part.get("functionCall").is_some()
                                        || part.get("inlineData").is_some()
                                        || part.get("fileData").is_some()
                                    {
                                        return false;
                                    }
                                    if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                                        let t = text.trim();
                                        t.is_empty()
                                            || t == "(no content)"
                                            || t == "·"
                                            || t == "..."
                                    } else {
                                        true
                                    }
                                })
                        });

                if is_empty_turn {
                    // 2. 客户端下发的空 model 尾轮（如 OpenCode 在流中断后的空续步）：直接剔除
                    contents.pop();
                    modified = true;
                    if contents.is_empty() {
                        contents.push(json!({
                            "role": "user",
                            "parts": [{ "text": TRANSIT_DEFENSE_FALLBACK_TEXT }]
                        }));
                    } else if let Some(new_last) = contents.last() {
                        let new_role = new_last.get("role").and_then(|r| r.as_str()).unwrap_or("");
                        let new_has_fr = new_last
                            .get("parts")
                            .and_then(|p| p.as_array())
                            .map_or(false, |parts| {
                                parts.iter().any(|p| p.get("functionResponse").is_some())
                            });
                        if (new_role == "model" || new_role == "assistant") && !new_has_fr {
                            contents.push(json!({
                                "role": "user",
                                "parts": [{ "text": TRANSIT_DEFENSE_FALLBACK_TEXT }]
                            }));
                        }
                    }
                } else {
                    // 3. 包含实质内容（如 assistant prefill）但未携带 functionResponse：
                    // Google 上游严格禁止纯 model 收尾，追加合规 user 垫片 (Fixes #3716)
                    tracing::warn!(
                        "[Defense] Gemini payload ended with non-empty model turn, appending user turn with '{}'",
                        TRANSIT_DEFENSE_FALLBACK_TEXT
                    );
                    contents.push(json!({
                        "role": "user",
                        "parts": [{ "text": TRANSIT_DEFENSE_FALLBACK_TEXT }]
                    }));
                    modified = true;
                }
            }
        }
    }

    if let Some(last_turn) = contents.last_mut() {
        let role = last_turn.get("role").and_then(|r| r.as_str()).unwrap_or("");
        if role == "user" {
            if let Some(parts) = last_turn.get_mut("parts").and_then(|p| p.as_array_mut()) {
                let has_substantive_part = parts.iter().any(|part| {
                    if part.get("functionCall").is_some()
                        || part.get("functionResponse").is_some()
                        || part.get("inlineData").is_some()
                        || part.get("fileData").is_some()
                    {
                        return true;
                    }
                    if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                        let t = text.trim();
                        !t.is_empty() && t != "(no content)" && t != "·"
                    } else {
                        false
                    }
                });

                if !has_substantive_part {
                    tracing::warn!(
                        "[Defense] Last user turn has no substantive content, normalizing to '{}'",
                        TRANSIT_DEFENSE_FALLBACK_TEXT
                    );
                    *parts = vec![json!({ "text": TRANSIT_DEFENSE_FALLBACK_TEXT })];
                    modified = true;
                }
            }
        }
    }

    modified
}

/// 安全地按最大字节数截断字符串切片，保证切片边界严格对齐在 UTF-8 字符边界上。
/// 若 max_bytes 恰好落在多字节字符中间，会自动向左回退到最近的合法字符边界。
pub fn safe_truncate_str(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// 安全地按最大字符数 (Unicode 标量值) 截断字符串切片。
/// 如果字符总数超过 max_chars，截取前 max_chars 个字符对应的有效切片。
pub fn safe_truncate_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => &s[..byte_idx],
        None => s,
    }
}

#[cfg(test)]
mod defense_tests {
    use super::*;

    #[test]
    fn test_ensure_gemini_payload_ends_with_user_empty() {
        let mut payload = json!({
            "contents": []
        });
        assert!(ensure_gemini_payload_ends_with_user(&mut payload));
        let contents = payload["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 1);
        assert_eq!(contents[0]["role"], "user");
        assert_eq!(
            contents[0]["parts"][0]["text"],
            TRANSIT_DEFENSE_FALLBACK_TEXT
        );
    }

    #[test]
    fn test_ensure_gemini_payload_ends_with_user_model_ending() {
        // 非空 model 轮次收尾（如 assistant prefill）：自动追加 user 兜底轮，防止 Google 400 (Fixes #3716)
        let mut payload = json!({
            "request": {
                "contents": [
                    { "role": "user", "parts": [{ "text": "hello" }] },
                    { "role": "model", "parts": [{ "text": "hi there" }] }
                ]
            }
        });
        assert!(ensure_gemini_payload_ends_with_user(&mut payload));
        let contents = payload["request"]["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 3);
        assert_eq!(contents[1]["role"], "model");
        assert_eq!(contents[2]["role"], "user");
        assert_eq!(
            contents[2]["parts"][0]["text"],
            TRANSIT_DEFENSE_FALLBACK_TEXT
        );
    }

    #[test]
    fn test_ensure_gemini_payload_ends_with_user_empty_model_ending() {
        // 空 model 轮次收尾（如客户端流中断后发起的空续步）：直接剔除该空尾轮，使会话恢复为合法 user 结尾 (Fixes #3716)
        let mut payload = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "hello" }] },
                { "role": "model", "parts": [] }
            ]
        });
        assert!(ensure_gemini_payload_ends_with_user(&mut payload));
        let contents = payload["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 1);
        assert_eq!(contents[0]["role"], "user");
        assert_eq!(contents[0]["parts"][0]["text"], "hello");

        // 空文本 model 轮次同样剔除
        let mut payload2 = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "hello" }] },
                { "role": "model", "parts": [{ "text": "  " }] }
            ]
        });
        assert!(ensure_gemini_payload_ends_with_user(&mut payload2));
        let contents2 = payload2["contents"].as_array().unwrap();
        assert_eq!(contents2.len(), 1);
        assert_eq!(contents2[0]["role"], "user");
    }

    #[test]
    fn test_ensure_gemini_payload_ends_with_user_no_content() {
        let mut payload = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "(no content)" }] }
            ]
        });
        assert!(ensure_gemini_payload_ends_with_user(&mut payload));
        let contents = payload["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 1);
        assert_eq!(
            contents[0]["parts"][0]["text"],
            TRANSIT_DEFENSE_FALLBACK_TEXT
        );
    }

    #[test]
    fn test_ensure_gemini_payload_ends_with_user_valid_untouched() {
        let mut payload = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "valid message" }] }
            ]
        });
        assert!(!ensure_gemini_payload_ends_with_user(&mut payload));
        let contents = payload["contents"].as_array().unwrap();
        assert_eq!(contents[0]["parts"][0]["text"], "valid message");
    }

    #[test]
    fn test_ensure_gemini_payload_ends_with_user_tool_turn_injected() {
        // 包含 functionResponse 的工具回执轮次：官方合法收尾，严格保持原样绝不追加 user 垫片 (Fixes #3629)
        let mut payload = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "run the tool" }] },
                {
                    "role": "model",
                    "parts": [
                        { "thought": true, "text": "I should call a tool." },
                        {
                            "functionCall": {
                                "id": "call_1",
                                "name": "run_command",
                                "args": { "CommandLine": "echo hi" }
                            },
                            "thoughtSignature": "AABBCC"
                        }
                    ]
                },
                {
                    "role": "model",
                    "parts": [
                        {
                            "functionResponse": {
                                "id": "call_1",
                                "name": "run_command",
                                "response": { "output": "hi\n" }
                            }
                        }
                    ]
                }
            ]
        });
        assert!(!ensure_gemini_payload_ends_with_user(&mut payload));
        let contents = payload["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 3);
        assert_eq!(contents[2]["role"], "model");
        assert!(contents[2]["parts"][0].get("functionResponse").is_some());
    }

    #[test]
    fn test_wrap_in_system_reminder() {
        use super::wrap_in_system_reminder;

        // Empty content returns empty string
        assert_eq!(wrap_in_system_reminder("   "), "");

        // Raw text gets wrapped with English reminder header
        let wrapped = wrap_in_system_reminder("Current date: 2026-09-19");
        assert!(wrapped.starts_with("<system-reminder>\nBefore the user's request for this turn"));
        assert!(wrapped.contains("Current date: 2026-09-19"));
        assert!(wrapped.ends_with("</system-reminder>"));

        // Already wrapped content is untouched (no double wrapping)
        let already = "<system-reminder>\nsome text\n</system-reminder>";
        assert_eq!(wrap_in_system_reminder(already), already);
    }

    #[test]
    fn test_safe_truncate_str_utf8_boundaries() {
        // "你好世界" 每个汉字 3 字节，共 12 字节:
        // '你': 0..3, '好': 3..6, '世': 6..9, '界': 9..12
        let text = "你好世界";
        assert_eq!(safe_truncate_str(text, 0), "");
        assert_eq!(safe_truncate_str(text, 1), ""); // 落在 '你' 中间，回退到 0
        assert_eq!(safe_truncate_str(text, 2), ""); // 落在 '你' 中间，回退到 0
        assert_eq!(safe_truncate_str(text, 3), "你");
        assert_eq!(safe_truncate_str(text, 4), "你"); // 落在 '好' 中间，回退到 3
        assert_eq!(safe_truncate_str(text, 5), "你");
        assert_eq!(safe_truncate_str(text, 6), "你好");
        assert_eq!(safe_truncate_str(text, 12), "你好世界");
        assert_eq!(safe_truncate_str(text, 100), "你好世界");

        // 验证 Issue #3493 场景：第 57 字节落在 3 字节中文字符内部
        // 构造 55 字节 ASCII + "中文测试"（每个 3 字节）
        // "中文测试" 从索引 55 开始: '中' (55..58)
        // 索引 57 正好落在 '中' 的中间 (55..58)
        let mut s3493 = "a".repeat(55);
        s3493.push_str("中文测试");
        assert!(!s3493.is_char_boundary(57));
        let truncated = safe_truncate_str(&s3493, 57);
        assert_eq!(truncated.len(), 55);
        assert_eq!(truncated, "a".repeat(55));

        // Emoji 测试 (4 字节: 🦀 0..4)
        let emoji = "🦀🦀";
        assert_eq!(safe_truncate_str(emoji, 2), "");
        assert_eq!(safe_truncate_str(emoji, 4), "🦀");
        assert_eq!(safe_truncate_str(emoji, 6), "🦀");
        assert_eq!(safe_truncate_str(emoji, 8), "🦀🦀");
    }

    #[test]
    fn test_safe_truncate_chars_utf8() {
        let text = "你好世界，Rust编程！";
        assert_eq!(safe_truncate_chars(text, 0), "");
        assert_eq!(safe_truncate_chars(text, 2), "你好");
        assert_eq!(safe_truncate_chars(text, 4), "你好世界");
        assert_eq!(safe_truncate_chars(text, 5), "你好世界，");
        assert_eq!(safe_truncate_chars(text, 100), text);

        let emoji_text = "🎉Hello世界🦀";
        assert_eq!(safe_truncate_chars(emoji_text, 1), "🎉");
        assert_eq!(safe_truncate_chars(emoji_text, 6), "🎉Hello");
        assert_eq!(safe_truncate_chars(emoji_text, 8), "🎉Hello世界");
        assert_eq!(safe_truncate_chars(emoji_text, 9), "🎉Hello世界🦀");
    }

    #[test]
    fn test_extract_multimodal_strictly_respects_image_whitelist_and_rejects_audio_and_files() {
        let fake_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

        // 1. 合法白名单图片 (PNG)：正常提取
        let mut extra_parts = Vec::new();
        let valid_img_text = format!("![screen](data:image/png;base64,{})", fake_png_b64);
        let res = extract_multimodal_from_tool_text(&valid_img_text, &mut extra_parts);
        assert_eq!(extra_parts.len(), 1);
        assert_eq!(extra_parts[0]["inlineData"]["mimeType"], "image/png");
        assert!(res.contains("[Image: forwarded to visual input (image/png)]"));

        // 2. 音频文件 (data:audio/mp3)：绝对不提取，保持原样透传
        let mut audio_parts = Vec::new();
        let audio_text = "Audio output: data:audio/mp3;base64,SUQzBAAAAAAAI1RTU0UAAAAPAAADTGF2ZjU4Ljc2LjEwMAAAAAAAAAAAAAAA";
        let res_audio = extract_multimodal_from_tool_text(audio_text, &mut audio_parts);
        assert_eq!(
            audio_parts.len(),
            0,
            "音频文件绝对不能被提取为 inlineData 多模态"
        );
        assert_eq!(res_audio, audio_text, "音频文本必须 100% 原始透传");

        // 3. PDF/文档文件 (data:application/pdf)：绝对不提取，保持原样透传
        let mut pdf_parts = Vec::new();
        let pdf_text = "PDF doc: data:application/pdf;base64,JVBERi0xLjQKJcOkw7zDtsOfCjIgMCBvYmoKPDwKL0xlbmd0aCAzIDA";
        let res_pdf = extract_multimodal_from_tool_text(pdf_text, &mut pdf_parts);
        assert_eq!(
            pdf_parts.len(),
            0,
            "PDF/文档文件绝对不能被提取为 inlineData 多模态"
        );
        assert_eq!(res_pdf, pdf_text, "PDF 文本必须 100% 原始透传");

        // 4. 非白名单图片格式 (SVG/TIFF)：绝对不提取，保持原样透传
        let mut svg_parts = Vec::new();
        let svg_text = "Vector icon: data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciPjwvc3ZnPg==";
        let res_svg = extract_multimodal_from_tool_text(svg_text, &mut svg_parts);
        assert_eq!(
            svg_parts.len(),
            0,
            "SVG 非标准光栅图片绝对不能被提取为 inlineData"
        );
        assert_eq!(res_svg, svg_text, "SVG 必须保持原始透传");

        // 5. JSON 格式工具输出中的音频或未知文件：绝对不提取
        let mut json_audio_parts = Vec::new();
        let json_audio = r#"{"type":"audio","image":"data:audio/wav;base64,UklGRiQAAABXQVZFZm10IBAAAAABAAEAQB8AAEAfAAABAAgAZGF0YQAAAAA="}"#;
        let res_json = extract_multimodal_from_tool_text(json_audio, &mut json_audio_parts);
        assert_eq!(
            json_audio_parts.len(),
            0,
            "JSON 中的音频字段绝对不能被误提取为多模态图片"
        );
        assert_eq!(res_json, json_audio);
    }

    #[test]
    fn test_issue_3540_terminal_stdout_with_data_uri_untainted_and_magic_bytes_enforced() {
        // 1. 终端 stdout 中打印带有截断或前缀的 data:image/ 文本（Issue #3540 典型场景）
        // 绝不能被误判为图片，必须 100% 原始透传，extra_parts 必须为 0
        let terminal_stdout =
            "image_url prefix: data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAA... len: 1132114";
        let mut parts = Vec::new();
        let res = extract_multimodal_from_tool_text(terminal_stdout, &mut parts);
        assert_eq!(parts.len(), 0, "终端 stdout 绝对不能被提取出 inlineData");
        assert_eq!(res, terminal_stdout, "终端 stdout 必须 100% 原始透传");

        // 2. 包含 mock 代码的终端文本
        let code_stdout = "assert_eq!(val, \"data:image/png;base64,AQ==\"); // mock test";
        let mut code_parts = Vec::new();
        let code_res = extract_multimodal_from_tool_text(code_stdout, &mut code_parts);
        assert_eq!(code_parts.len(), 0);
        assert_eq!(code_res, code_stdout);

        // 3. validate_and_sanitize_inline_data 严格校验图片文件头魔数 (Magic Bytes)
        // 纯文本伪装成 image/png（例如 "Hello World 123" 的 Base64：SGVsbG8gV29ybGQgMTIz）
        let text_b64 = "SGVsbG8gV29ybGQgMTIz";
        assert_eq!(
            validate_and_sanitize_inline_data(Some("image/png"), text_b64),
            None,
            "缺少 PNG 魔数的纯文本 Base64 必须被坚决拒收"
        );
        assert_eq!(
            validate_and_sanitize_inline_data(Some("image/jpeg"), text_b64),
            None,
            "缺少 JPEG 魔数的纯文本 Base64 必须被坚决拒收"
        );
        assert_eq!(
            validate_and_sanitize_inline_data(None, text_b64),
            None,
            "无 MIME 且无魔数的纯文本 Base64 必须被坚决拒收"
        );

        // 4. 截断破损图片深度防御：验证 21 字节断头图片或缺少闭合标志的图片被坚决拒收
        use base64::Engine as _;
        // 4.1 只有前 21 字节的断头 PNG（带魔数头，但无 IEND，长度过小）
        let truncated_png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00";
        let truncated_png_b64 =
            base64::engine::general_purpose::STANDARD.encode(truncated_png_bytes);
        assert_eq!(
            validate_and_sanitize_inline_data(Some("image/png"), &truncated_png_b64),
            None,
            "21 字节断头且缺少 IEND 的 PNG 必须被拒收，防止穿透导致上游 400"
        );

        // 4.2 截断缺少 EOI 闭合标记的 JPEG
        let truncated_jpeg_bytes =
            b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00";
        let truncated_jpeg_b64 =
            base64::engine::general_purpose::STANDARD.encode(truncated_jpeg_bytes);
        assert_eq!(
            validate_and_sanitize_inline_data(Some("image/jpeg"), &truncated_jpeg_b64),
            None,
            "缺少 \\xff\\xd9 闭合标记的截断 JPEG 必须被拒收"
        );

        // 4.3 完整合法 1x1 PNG：必须正常放行
        let valid_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let valid_res = validate_and_sanitize_inline_data(Some("image/png"), valid_png_b64);
        assert!(valid_res.is_some(), "完整有效的 PNG 图片必须正常通过校验");
        assert_eq!(valid_res.unwrap().0, "image/png");
    }

    #[test]
    fn test_map_claude_tool_choice_to_gemini() {
        // 1. auto
        let auto_choice = json!({"type": "auto"});
        let mapped = map_claude_tool_choice_to_gemini(&auto_choice).unwrap();
        assert_eq!(mapped["functionCallingConfig"]["mode"], "AUTO");

        // 2. any
        let any_choice = json!({"type": "any"});
        let mapped = map_claude_tool_choice_to_gemini(&any_choice).unwrap();
        assert_eq!(mapped["functionCallingConfig"]["mode"], "ANY");

        // 3. tool by name
        let tool_choice = json!({"type": "tool", "name": "lookup_user"});
        let mapped = map_claude_tool_choice_to_gemini(&tool_choice).unwrap();
        assert_eq!(mapped["functionCallingConfig"]["mode"], "ANY");
        assert_eq!(
            mapped["functionCallingConfig"]["allowedFunctionNames"][0],
            "lookup_user"
        );

        // 4. none
        let none_choice = json!({"type": "none"});
        let mapped = map_claude_tool_choice_to_gemini(&none_choice).unwrap();
        assert_eq!(mapped["functionCallingConfig"]["mode"], "NONE");

        // 5. invalid / absent
        let invalid = json!({"type": "unknown_mode"});
        assert!(map_claude_tool_choice_to_gemini(&invalid).is_none());
    }

    #[test]
    fn test_map_openai_tool_choice_to_gemini() {
        // 1. "auto"
        let auto_choice = json!("auto");
        let mapped = map_openai_tool_choice_to_gemini(&auto_choice).unwrap();
        assert_eq!(mapped["functionCallingConfig"]["mode"], "AUTO");

        // 2. "required"
        let req_choice = json!("required");
        let mapped = map_openai_tool_choice_to_gemini(&req_choice).unwrap();
        assert_eq!(mapped["functionCallingConfig"]["mode"], "ANY");

        // 3. "none"
        let none_choice = json!("none");
        let mapped = map_openai_tool_choice_to_gemini(&none_choice).unwrap();
        assert_eq!(mapped["functionCallingConfig"]["mode"], "NONE");

        // 4. {"type": "function", "function": {"name": "query_db"}}
        let func_choice = json!({
            "type": "function",
            "function": { "name": "query_db" }
        });
        let mapped = map_openai_tool_choice_to_gemini(&func_choice).unwrap();
        assert_eq!(mapped["functionCallingConfig"]["mode"], "ANY");
        assert_eq!(
            mapped["functionCallingConfig"]["allowedFunctionNames"][0],
            "query_db"
        );
    }

    #[test]
    fn test_resolve_official_fingerprint_for_account() {
        assert_eq!(
            resolve_official_fingerprint_for_account("user@gmail.com", false),
            ("antigravity", "ANTIGRAVITY")
        );
        assert_eq!(
            resolve_official_fingerprint_for_account("user@googlemail.com", false),
            ("antigravity", "ANTIGRAVITY")
        );
        assert_eq!(
            resolve_official_fingerprint_for_account("corp@company.com", true),
            ("antigravity", "ANTIGRAVITY")
        );
        assert_eq!(
            resolve_official_fingerprint_for_account("corp@company.com", false),
            ("jetski", "JETSKI")
        );
        assert_eq!(
            resolve_official_fingerprint_for_account("", false),
            ("antigravity", "ANTIGRAVITY")
        );
    }
}
