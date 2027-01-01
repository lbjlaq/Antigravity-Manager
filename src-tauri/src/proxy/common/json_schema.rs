use serde_json::{json, Value};

pub const MAX_CLEAN_RECURSION_DEPTH: usize = 64;
pub const MAX_REF_RECURSION_DEPTH: usize = 64;
pub const MAX_DESCRIPTION_LENGTH: usize = 8192;
/// 单次转换内允许由 $ref 展开复制的 JSON 节点总数上限 (Fixes #4332)。
///
/// active_refs 只能挡住祖先链上的循环引用，挡不住菱形引用：同一个定义被
/// 两个兄弟节点引用时会被完整展开两次，层数稍深就是指数级膨胀。预算按
/// 每次展开实际复制的节点数计费并在复制前检查，所以展开后的总量被
/// 输入大小加这个上限 bound 住，与引用层数无关。10000 个节点远高于
/// 正常工具 schema 的展开规模（通常几百到几千节点），只会截断病态输入。
pub const MAX_REF_EXPANSION_NODES: usize = 10_000;

/// Gemini `FunctionDeclaration` 根层允许出现的字段。
/// v1internal / Business AI Code 端点都按 protobuf 严格校验，未知字段会直接返回
/// `Invalid JSON payload received. Unknown name "<field>" at 'request.tools[0].function_declarations[N]'`。
/// 客户端工具包装（如 MCP / namespace 工具对象携带的 `tools`）必须在这层之前被剥离。
pub(crate) const FUNCTION_DECLARATION_FIELDS: [&str; 6] = [
    "name",
    "description",
    "parameters",
    "parametersJsonSchema",
    "response",
    "responseJsonSchema",
];

/// 过滤 `FunctionDeclaration` 根层的未知字段，只保留 Gemini 协议允许的键。
/// 只处理根层键名，不触碰 `parameters` 内部的 JSON Schema。返回是否发生了裁剪。
pub fn sanitize_function_declaration_root(value: &mut Value) -> bool {
    let Some(obj) = value.as_object_mut() else {
        return false;
    };
    let before = obj.len();
    obj.retain(|key, _| FUNCTION_DECLARATION_FIELDS.contains(&key.as_str()));
    obj.len() != before
}

/// 规范化工具或参数的描述文本：
/// 1. 保持客户端原始换行与排版格式不变，避免折叠导致指令可读性下降；
/// 2. 仅对超过安全预算（8192 字符）的极端超长描述进行截断，防止上游解析溢出或拒收。
pub fn sanitize_description(s: &str) -> String {
    if s.chars().count() <= MAX_DESCRIPTION_LENGTH {
        s.to_string()
    } else {
        let truncated: String = s
            .chars()
            .take(MAX_DESCRIPTION_LENGTH.saturating_sub(15))
            .collect();
        format!("{}... [truncated]", truncated)
    }
}

/// 递归清理 JSON Schema 以符合 Gemini 接口要求
///
/// 1. [New] 展开 $ref 和 $defs: 将引用替换为实际定义，解决 Gemini 不支持 $ref 的问题
/// 2. 移除不支持的字段: $schema, additionalProperties, format, default, uniqueItems, validation fields
/// 3. 处理联合类型: ["string", "null"] -> "string"
/// 4. [NEW] 处理 anyOf 联合类型: anyOf: [{"type": "string"}, {"type": "null"}] -> "type": "string"
/// 5. 将 type 字段的值转换为小写 (Gemini v1internal 要求)
/// 6. 移除数字校验字段: multipleOf, exclusiveMinimum, exclusiveMaximum 等
/// 清洗用于 responseSchema 的 JSON Schema
pub fn clean_response_schema(value: &mut Value) {
    clean_json_schema(value);
}

pub fn clean_json_schema(value: &mut Value) {
    clean_json_schema_with_ref_budget(value, MAX_REF_EXPANSION_NODES);
}

fn clean_json_schema_with_ref_budget(value: &mut Value, ref_expansion_budget: usize) {
    // 0. 预处理：展开 $ref (Schema Flattening)
    // [FIX #952] 递归收集所有层级的 $defs/definitions，而非仅从根层级提取
    let mut all_defs = serde_json::Map::new();
    collect_all_defs(value, &mut all_defs);

    // 移除根层级的 $defs/definitions (保持向后兼容)
    if let Value::Object(map) = value {
        map.remove("$defs");
        map.remove("definitions");
    }

    // [FIX #952] 始终运行 flatten_refs，即使 defs 为空
    // 这样可以捕获并处理无法解析的 $ref (降级为 string 类型)
    if let Value::Object(map) = value {
        let mut active_refs = std::collections::HashSet::new();
        // 预算状态只活在本次转换内，下一次请求重新计数，不受本次耗尽影响。
        let mut budget = RefExpansionBudget::new(ref_expansion_budget);
        flatten_refs(map, &all_defs, 0, &mut active_refs, &mut budget);
    }

    // 递归清理
    clean_json_schema_recursive(value, true, 0);
}

/// 清洗 JSON Schema 以符合 Gemini 接口要求
///
/// 遵循纯粹协议透传原则，不执行任何特定工具的私有适配逻辑
pub fn clean_json_schema_for_tool(value: &mut Value, _tool_name: &str) {
    clean_json_schema(value);
}

/// [NEW #952] 递归收集所有层级的 $defs 和 definitions
///
/// MCP 工具的 schema 可能在任意嵌套层级定义 $defs，而非仅在根层级。
/// 此函数深度遍历整个 schema，收集所有定义到统一的 map 中。
fn collect_all_defs(value: &Value, defs: &mut serde_json::Map<String, Value>) {
    if let Value::Object(map) = value {
        // 收集当前层级的 $defs
        if let Some(Value::Object(d)) = map.get("$defs") {
            for (k, v) in d {
                // 避免覆盖已存在的定义（先定义的优先）
                defs.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        // 收集当前层级的 definitions (Draft-07 风格)
        if let Some(Value::Object(d)) = map.get("definitions") {
            for (k, v) in d {
                defs.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        // 递归处理所有子节点
        for (key, v) in map {
            // 跳过 $defs/definitions 本身，避免重复处理
            if key != "$defs" && key != "definitions" {
                collect_all_defs(v, defs);
            }
        }
    } else if let Value::Array(arr) = value {
        for item in arr {
            collect_all_defs(item, defs);
        }
    }
}

/// 单次转换内的 $ref 展开预算 (Fixes #4332)。
///
/// 按复制的 JSON 节点数计费而不是按展开次数：一个很大的定义被引用
/// 两次和一个小定义被引用很多次，内存代价由复制总量决定。每个定义的
/// 节点数只统计一次并缓存，避免每次引用都重数一遍大定义。
struct RefExpansionBudget {
    limit: usize,
    remaining: usize,
    def_node_counts: std::collections::HashMap<String, usize>,
}

impl RefExpansionBudget {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            remaining: limit,
            def_node_counts: std::collections::HashMap::new(),
        }
    }

    /// 复制或展开前检查：预算够才扣费并放行，不够则不扣费，
    /// 这样后面更小的引用仍有机会展开，总量依然有界。
    fn try_charge(&mut self, ref_name: &str, def_schema: &Value) -> bool {
        let cap = self.limit.saturating_add(1);
        let cost = *self
            .def_node_counts
            .entry(ref_name.to_string())
            .or_insert_with(|| count_json_nodes_capped(def_schema, cap));
        if cost > self.remaining {
            return false;
        }
        self.remaining -= cost;
        true
    }
}

/// 迭代统计 JSON 节点数，超过 cap 就提前返回，避免为病态大定义做无用功。
fn count_json_nodes_capped(value: &Value, cap: usize) -> usize {
    let mut count = 0usize;
    let mut stack = vec![value];
    while let Some(current) = stack.pop() {
        count += 1;
        if count > cap {
            return count;
        }
        match current {
            Value::Object(map) => stack.extend(map.values()),
            Value::Array(arr) => stack.extend(arr.iter()),
            _ => {}
        }
    }
    count
}

/// 把无法展开的 $ref 降级为安全终结节点，沿用现有的 unresolved/cyclic 方式：
/// 保留节点上已有的 description 并追加原因提示。
fn degrade_ref(map: &mut serde_json::Map<String, Value>, terminal_type: &str, hint: String) {
    map.insert("type".to_string(), serde_json::json!(terminal_type));
    let desc_val = map
        .entry("description".to_string())
        .or_insert_with(|| Value::String(String::new()));
    if let Value::String(s) = desc_val {
        if !s.contains(&hint) {
            if !s.is_empty() {
                s.push(' ');
            }
            s.push_str(&hint);
        }
    }
}

/// 递归展开 $ref，带有活跃祖先集合跟踪，防止循环/自引用导致指数级内存爆炸 (Fixes #3690)，
/// 并受单次转换的展开预算约束，防止菱形引用指数膨胀 (Fixes #4332)
fn flatten_refs(
    map: &mut serde_json::Map<String, Value>,
    defs: &serde_json::Map<String, Value>,
    depth: usize,
    active_refs: &mut std::collections::HashSet<String>,
    budget: &mut RefExpansionBudget,
) {
    if depth > MAX_REF_RECURSION_DEPTH {
        if map.contains_key("$ref") {
            tracing::warn!("[Schema-Flatten] Max recursion depth reached with unexpanded $ref, stopping ref expansion.");
            if let Some(Value::String(ref_path)) = map.remove("$ref") {
                let hint = format!("(Unresolved $ref: {})", ref_path);
                degrade_ref(map, "string", hint);
            }
        }
        return;
    }

    // 检查并替换 $ref
    if let Some(Value::String(ref_path)) = map.remove("$ref") {
        // 解析引用名 (例如 #/$defs/MyType -> MyType)
        let ref_name = ref_path.split('/').last().unwrap_or(&ref_path);

        // [FIX #3690] 循环引用检测：若当前引用已处于活跃展开祖先链路中，停止递归展开并降级为安全终结 Object，
        // 杜绝分支因子 b >= 2 时产生 2^64 指数级膨胀导致 Linux VPS OOM (SIGKILL 137) 崩溃
        if active_refs.contains(ref_name) {
            tracing::warn!(
                ref_name,
                depth,
                "[Schema-Flatten] Cyclic $ref detected, degrading to safe terminal object."
            );
            let hint = format!("(Cyclic $ref: {})", ref_path);
            degrade_ref(map, "object", hint);
            return;
        }

        if let Some(def_schema) = defs.get(ref_name) {
            // 将定义的内容合并到当前 map
            if let Value::Object(def_map) = def_schema {
                // [FIX #4332] 复制或展开前先按复制节点数扣预算，超限沿用
                // 现有安全降级：终结为 string 并在 description 里留原因。
                // 被截断的参数失去原结构，但请求仍可进行，且总量有界。
                if !budget.try_charge(ref_name, def_schema) {
                    tracing::warn!(
                        ref_name,
                        depth,
                        "[Schema-Flatten] $ref expansion budget exceeded, degrading to safe terminal string."
                    );
                    let hint = format!("(Ref expansion budget exceeded: {})", ref_path);
                    degrade_ref(map, "string", hint);
                    return;
                }
                for (k, v) in def_map {
                    // 仅当当前 map 没有该 key 时才插入 (避免覆盖)
                    // 但通常 $ref 节点不应该有其他属性
                    map.entry(k.clone()).or_insert_with(|| v.clone());
                }

                // 递归处理刚刚合并进来的内容：将当前类型压入活跃祖先集合
                active_refs.insert(ref_name.to_string());
                if map.contains_key("$ref") {
                    flatten_refs(map, defs, depth + 1, active_refs, budget);
                } else {
                    for (_, v) in map.iter_mut() {
                        if let Value::Object(child_map) = v {
                            flatten_refs(child_map, defs, depth + 1, active_refs, budget);
                        } else if let Value::Array(arr) = v {
                            for item in arr {
                                if let Value::Object(item_map) = item {
                                    flatten_refs(item_map, defs, depth + 1, active_refs, budget);
                                }
                            }
                        }
                    }
                }
                active_refs.remove(ref_name);
                return;
            }
        } else {
            // [FIX #952] 无法解析的 $ref: 转换为宽松的 string 类型，避免 API 400 错误
            // 这比让请求失败要好，至少工具调用仍可进行
            let hint = format!("(Unresolved $ref: {})", ref_path);
            degrade_ref(map, "string", hint);
            return;
        }
    }

    // 遍历子节点 (仅当当前 map 原生未持有顶层 $ref 时执行，避免双重重复遍历)
    for (_, v) in map.iter_mut() {
        if let Value::Object(child_map) = v {
            flatten_refs(child_map, defs, depth + 1, active_refs, budget);
        } else if let Value::Array(arr) = v {
            for item in arr {
                if let Value::Object(item_map) = item {
                    flatten_refs(item_map, defs, depth + 1, active_refs, budget);
                }
            }
        }
    }
}

/// [FIX #3682] 递归深度达到上限时的防御性合规兜底（Fail-safe Fallback）。
///
/// 使用基于堆的显式迭代遍历，杜绝调用栈溢出风险。
/// 确保即便是超过最大递归深度的深层节点，也不会将违背 Gemini Schema Protobuf 约束的非法结构透传上游：
/// 1. 所有 type == "array" 的节点若缺失 items，强制注入 items: {"type": "string"}；
/// 2. 包含 properties 的节点若缺失 type，补全 type: "object"；
/// 3. 若 properties 不是 Object，归一化为 {}；
/// 4. 若 type == "object" 或包含 properties 却包含 items，移除 items 避免 Gemini 400；
/// 5. 剔除非 Object 的 items，防止 bare boolean 等非法项上送。
fn apply_minimal_failsafe(root: &mut Value) {
    let mut stack = vec![root];
    while let Some(current) = stack.pop() {
        match current {
            Value::Object(map) => {
                let is_array = match map.get("type") {
                    Some(Value::String(s)) => s.eq_ignore_ascii_case("array"),
                    Some(Value::Array(arr)) => arr.iter().any(|v| {
                        v.as_str()
                            .map(|s| s.eq_ignore_ascii_case("array"))
                            .unwrap_or(false)
                    }),
                    _ => false,
                };
                let is_object = if is_array {
                    false
                } else {
                    map.get("type")
                        .and_then(Value::as_str)
                        .map(|t| t.eq_ignore_ascii_case("object"))
                        .unwrap_or(false)
                        || map.contains_key("properties")
                };

                if is_array {
                    // [FIX #3682] 数组节点不可携带 properties（Gemini Protobuf 严格禁止 ARRAY 包含 properties）
                    // 并且必须保障 items 存在，杜绝因包含 properties 误走 is_object 将 items 删除导致 400 INVALID_ARGUMENT
                    map.insert("type".to_string(), Value::String("array".to_string()));
                    map.remove("properties");
                    if let Some(items) = map.get("items") {
                        if !items.is_object() {
                            map.remove("items");
                        }
                    }
                    if !map.contains_key("items") {
                        map.insert("items".to_string(), json!({ "type": "string" }));
                    }
                } else if is_object {
                    if !map.contains_key("type") {
                        map.insert("type".to_string(), Value::String("object".to_string()));
                    }
                    map.remove("items");

                    if let Some(props) = map.get_mut("properties") {
                        if !props.is_object() {
                            *props = json!({});
                        }
                    }
                }

                // 压入子节点继续迭代合规兜底
                for v in map.values_mut() {
                    if v.is_object() || v.is_array() {
                        stack.push(v);
                    }
                }
            }
            Value::Array(arr) => {
                for item in arr.iter_mut() {
                    if item.is_object() || item.is_array() {
                        stack.push(item);
                    }
                }
            }
            _ => {}
        }
    }
}

fn clean_json_schema_recursive(value: &mut Value, is_schema_node: bool, depth: usize) -> bool {
    if depth > MAX_CLEAN_RECURSION_DEPTH {
        tracing::warn!(
            depth,
            max = MAX_CLEAN_RECURSION_DEPTH,
            "[Schema-Clean] Max recursion depth reached in clean_json_schema_recursive, applying minimal failsafe"
        );
        apply_minimal_failsafe(value);
        return false;
    }
    let mut is_effectively_nullable = false;

    match value {
        Value::Object(map) => {
            // 0. [NEW] 合并 allOf
            merge_all_of(map);

            // 0.1 [NEW #3327] 规范化 const 关键字 (转换为 enum 与对应 type)
            // Gemini/Vertex 的 Schema proto 不支持 const，直接传入会导致 400 INVALID_ARGUMENT
            // 例如 {"const": "element"} -> {"type": "string", "enum": ["element"]}
            if let Some(const_val) = map.remove("const") {
                if !map.contains_key("type") {
                    let inferred_type = match &const_val {
                        Value::String(_) => Some("string"),
                        Value::Number(n) => {
                            if n.is_i64() || n.is_u64() {
                                Some("integer")
                            } else {
                                Some("number")
                            }
                        }
                        Value::Bool(_) => Some("boolean"),
                        Value::Array(_) => Some("array"),
                        Value::Object(_) => Some("object"),
                        Value::Null => None,
                    };
                    if let Some(t) = inferred_type {
                        map.insert("type".to_string(), Value::String(t.to_string()));
                    }
                }
                let enum_entry = map
                    .entry("enum".to_string())
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Value::Array(enum_arr) = enum_entry {
                    if !enum_arr.contains(&const_val) {
                        enum_arr.push(const_val);
                    }
                }
            }

            // 0.5 [NEW] 结构归一化 (Normalization)
            // 针对某些 MCP 工具（如 pencil）误用 items 定义对象属性的情况进行修复。
            // 如果 type=object 或包含 properties，但又定义了 items，Gemini 会因为 items 只能出现在 array 中而报错。
            // 我们将 items 的内容“对齐”到 properties 中。
            // [FIX #3682] 注意：若节点显式为 array 类型，严禁误判为 Object 并偷走 items，而是应该移除其非法携带的 properties！
            let is_explicit_array = map
                .get("type")
                .and_then(Value::as_str)
                .map(|t| t.eq_ignore_ascii_case("array"))
                .unwrap_or(false);

            if is_explicit_array {
                map.remove("properties");
            } else if map.get("type").and_then(|t| t.as_str()) == Some("object")
                || map.contains_key("properties")
            {
                if let Some(items) = map.remove("items") {
                    tracing::warn!("[Schema-Normalization] Found 'items' in an Object-like node. Moving content to 'properties'.");
                    let target_props = map
                        .entry("properties".to_string())
                        .or_insert_with(|| json!({}));
                    if let Some(target_map) = target_props.as_object_mut() {
                        if let Some(source_map) = items.as_object() {
                            for (k, v) in source_map {
                                target_map.entry(k.clone()).or_insert_with(|| v.clone());
                            }
                        }
                    }
                }
            }

            // 1. [CRITICAL] 深度递归处理子项
            // 处理 properties (对象)
            // [FIX] Gemini's Schema proto requires `properties` to be an object (map<string, Schema>).
            // Non-object values (null, [], boolean, etc.) trigger upstream 400 errors.
            // Normalize non-object `properties` to an empty object `{}`.
            if let Some(props_val) = map.get_mut("properties") {
                if !props_val.is_object() {
                    *props_val = json!({});
                }
            }

            if let Some(Value::Object(props)) = map.get_mut("properties") {
                // [FIX] Drop boolean / non-object sub-schemas. JSON Schema allows
                // `prop: true|false`, but Gemini's Schema proto requires every property
                // value to be an object; a bare boolean triggers an upstream 400
                // ("Invalid value at '...properties[N].value' ... false").
                let dropped_keys: Vec<String> = props
                    .iter()
                    .filter(|(_, v)| !v.is_object())
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in &dropped_keys {
                    props.remove(k);
                }

                let mut nullable_keys = std::collections::HashSet::new();
                for (k, v) in props.iter_mut() {
                    // properties 的每一个值都必须是一个独立的 Schema 节点
                    if clean_json_schema_recursive(v, true, depth + 1) {
                        nullable_keys.insert(k.clone());
                    }
                }
                let valid_keys: std::collections::HashSet<String> = props.keys().cloned().collect();

                if let Some(Value::Array(req_arr)) = map.get_mut("required") {
                    req_arr.retain(|r| {
                        r.as_str()
                            .map(|s| {
                                valid_keys.contains(s)
                                    && !nullable_keys.contains(s)
                                    && !dropped_keys.iter().any(|d| d == s)
                            })
                            .unwrap_or(false)
                    });
                    if req_arr.is_empty() {
                        map.remove("required");
                    }
                }

                // [NEW] 隐式类型注入：如果有 properties 但没 type，补全为 object
                if !map.contains_key("type") {
                    map.insert("type".to_string(), Value::String("object".to_string()));
                }
            }

            // 处理 items (数组)
            // [FIX] items must be a Schema object; drop bare boolean / invalid items
            // (JSON Schema allows boolean `items`, Gemini's Schema proto rejects it).
            if map.get("items").map(|i| !i.is_object()).unwrap_or(false) {
                map.remove("items");
            }
            if let Some(items) = map.get_mut("items") {
                // items 的内容必须是一个独立的 Schema 节点
                clean_json_schema_recursive(items, true, depth + 1);

                // [NEW] 隐式类型注入：如果有 items 但没 type，补全为 array
                if !map.contains_key("type") {
                    map.insert("type".to_string(), Value::String("array".to_string()));
                }
            }

            // Gemini's Schema proto requires every ARRAY node to declare `items`,
            // including nested arrays. JSON Schema permits an itemless array, so
            // clients such as Claude Code may legitimately emit {"type":"array"}.
            // Use a string item schema as a Gemini-compatible fallback for these
            // otherwise unconstrained arrays.
            let is_array = match map.get("type") {
                Some(Value::String(s)) => s.eq_ignore_ascii_case("array"),
                Some(Value::Array(arr)) => arr.iter().any(|v| {
                    v.as_str()
                        .map(|s| s.eq_ignore_ascii_case("array"))
                        .unwrap_or(false)
                }),
                _ => false,
            };
            if is_array && !map.contains_key("items") {
                map.insert("items".to_string(), json!({ "type": "string" }));
            }

            // Fallback: 对既没有 properties 也没有 items 的常规对象进行清理
            if !map.contains_key("properties") && !map.contains_key("items") {
                for (k, v) in map.iter_mut() {
                    // 排除掉关键字
                    if k != "anyOf" && k != "oneOf" && k != "allOf" && k != "enum" && k != "type" {
                        clean_json_schema_recursive(v, false, depth + 1);
                    }
                }
            }

            // 1.5. [FIX] 递归清理 anyOf/oneOf 数组中的每个分支
            // 必须在合并逻辑之前执行，确保合并的分支已经被清洗
            if let Some(Value::Array(any_of)) = map.get_mut("anyOf") {
                for branch in any_of.iter_mut() {
                    clean_json_schema_recursive(branch, true, depth + 1);
                }
            }
            if let Some(Value::Array(one_of)) = map.get_mut("oneOf") {
                for branch in one_of.iter_mut() {
                    clean_json_schema_recursive(branch, true, depth + 1);
                }
            }

            // 2. [FIX #815] 处理 anyOf/oneOf 联合类型: 合并属性或择优选择分支
            let mut union_to_merge = None;
            if let Some(Value::Array(any_of)) = map.get("anyOf") {
                union_to_merge = Some(any_of.clone());
            } else if let Some(Value::Array(one_of)) = map.get("oneOf") {
                union_to_merge = Some(one_of.clone());
            }

            if let Some(union_array) = union_to_merge {
                // Discriminated unions (several object branches, e.g. one per `action`)
                // are merged so no branch's properties or enum values are dropped.
                let selected = merge_object_union_branches(&union_array)
                    .or_else(|| extract_best_schema_from_union(&union_array));
                if let Some(best_branch) = selected {
                    if let Value::Object(branch_obj) = best_branch {
                        // 合并分支属性到当前 map
                        for (k, v) in branch_obj {
                            if k == "properties" {
                                if let Some(target_props) = map
                                    .entry("properties".to_string())
                                    .or_insert_with(|| Value::Object(serde_json::Map::new()))
                                    .as_object_mut()
                                {
                                    if let Some(source_props) = v.as_object() {
                                        for (pk, pv) in source_props {
                                            target_props
                                                .entry(pk.clone())
                                                .or_insert_with(|| pv.clone());
                                        }
                                    }
                                }
                            } else if k == "required" {
                                if let Some(target_req) = map
                                    .entry("required".to_string())
                                    .or_insert_with(|| Value::Array(Vec::new()))
                                    .as_array_mut()
                                {
                                    if let Some(source_req) = v.as_array() {
                                        for rv in source_req {
                                            if !target_req.contains(rv) {
                                                target_req.push(rv.clone());
                                            }
                                        }
                                    }
                                }
                            } else if !map.contains_key(&k) {
                                map.insert(k, v);
                            }
                        }
                    }
                }
            }

            // 3. [SAFETY] 检查当前对象是否为 JSON Schema 节点
            // 只有当对象看起来像 Schema (包含 type, properties, items, enum, anyOf 等) 时，才执行白名单过滤。
            // 否则，如果它是一个普通的 Value (如 request.rs 中的 functionCall 对象)，直接应用激进过滤会破坏结构。
            let allowed_fields = [
                "type",
                "description",
                "properties",
                "required",
                "items",
                "enum",
                "title",
            ];

            let has_standard_keyword = map.keys().any(|k| allowed_fields.contains(&k.as_str()));

            // [NEW] 启发式修复：如果明确是 Schema 节点，但没有标准关键字，却有其他 Key
            // 我们推测这是一个“简写”的对象定义，尝试将其内部 Key 移动到 properties 中。
            // 补充：必须确保它不是工具调用或结果 (含有 functionCall/functionResponse/args 等)，防止运行时参数结构被破坏。
            let is_not_schema_payload = map.contains_key("functionCall")
                || map.contains_key("functionResponse")
                || map.contains_key("args")
                || map.contains_key("tool_calls")
                || map.contains_key("tool_call_id");
            if is_schema_node && !has_standard_keyword && !map.is_empty() && !is_not_schema_payload
            {
                let mut properties = serde_json::Map::new();
                let keys: Vec<String> = map.keys().cloned().collect();
                for k in keys {
                    if let Some(v) = map.remove(&k) {
                        properties.insert(k, v);
                    }
                }
                map.insert("type".to_string(), Value::String("object".to_string()));
                map.insert("properties".to_string(), Value::Object(properties));

                // 递归清理刚刚移动进去的属性
                if let Some(Value::Object(props_map)) = map.get_mut("properties") {
                    for v in props_map.values_mut() {
                        clean_json_schema_recursive(v, true, depth + 1);
                    }
                }
            }

            let looks_like_schema = is_schema_node && !is_not_schema_payload;

            if looks_like_schema {
                // 4. [CRITICAL] 白名单过滤：彻底物理移除 Gemini 不支持的内容，防止 400 错误
                let keys_to_remove: Vec<String> = map
                    .keys()
                    .filter(|k| !allowed_fields.contains(&k.as_str()))
                    .cloned()
                    .collect();
                for k in keys_to_remove {
                    map.remove(&k);
                }

                // 5. 保持客户端原始 description 文本，不折叠换行，不截断内容，保证完全保真透传

                // 6. [SAFETY] 处理空 Object
                // [FIX] 移除 reason 字段注入逻辑
                // 之前的实现会为空 Object 注入 reason 字段，导致 Gemini CLI 等工具报 "malformed function call"
                // 因为模型会生成包含 reason 参数的调用，但工具定义中并没有这个参数
                // 现在改为：空 Object 保持空的 properties，让 Gemini 模型自行决定是否需要参数
                let is_object_type = map
                    .get("type")
                    .and_then(|t| t.as_str())
                    .map(|t| t.eq_ignore_ascii_case("object"))
                    .unwrap_or(false);
                if is_object_type {
                    if !map.contains_key("properties") {
                        map.insert("properties".to_string(), serde_json::json!({}));
                    }
                }

                // 7. [SAFETY] Required 字段对齐
                let valid_prop_keys: Option<std::collections::HashSet<String>> = map
                    .get("properties")
                    .and_then(|p| p.as_object())
                    .map(|obj| obj.keys().cloned().collect());

                if let Some(required_val) = map.get_mut("required") {
                    if let Some(req_arr) = required_val.as_array_mut() {
                        if let Some(keys) = &valid_prop_keys {
                            req_arr
                                .retain(|k| k.as_str().map(|s| keys.contains(s)).unwrap_or(false));
                        } else {
                            req_arr.clear();
                        }
                    }
                }

                if !map.contains_key("type") {
                    if map.contains_key("enum") {
                        map.insert("type".to_string(), Value::String("string".to_string()));
                    } else if map.contains_key("properties") {
                        map.insert("type".to_string(), Value::String("object".to_string()));
                    } else if map.contains_key("items") {
                        map.insert("type".to_string(), Value::String("array".to_string()));
                    }
                }

                // [IMPROVED] 提前计算回退类型以避免借用冲突
                let fallback = if map.contains_key("properties") {
                    "object"
                } else if map.contains_key("items") {
                    "array"
                } else {
                    "string"
                };

                // 8. 处理 type 字段
                if let Some(type_val) = map.get_mut("type") {
                    let mut selected_type = None;
                    match type_val {
                        Value::String(s) => {
                            let lower = s.to_lowercase();
                            if lower == "null" {
                                is_effectively_nullable = true;
                            } else {
                                selected_type = Some(lower);
                            }
                        }
                        Value::Array(arr) => {
                            for item in arr {
                                if let Value::String(s) = item {
                                    let lower = s.to_lowercase();
                                    if lower == "null" {
                                        is_effectively_nullable = true;
                                    } else if selected_type.is_none() {
                                        selected_type = Some(lower);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }

                    *type_val =
                        Value::String(selected_type.unwrap_or_else(|| fallback.to_string()));
                }

                if is_effectively_nullable {
                    let desc_val = map
                        .entry("description".to_string())
                        .or_insert_with(|| Value::String("".to_string()));
                    if let Value::String(s) = desc_val {
                        if !s.contains("nullable") {
                            if !s.is_empty() {
                                s.push(' ');
                            }
                            s.push_str("(nullable)");
                        }
                    }
                }

                // 9. [FIX #2041] Enum 强制规范化为符合 Gemini Protobuf 约束的形式：
                // a. Enum 元素强制转字符串，并剔除空字符串 (Gemini 约束: Schema.enum[i]: cannot be empty)
                // b. 若剔除后数组为空，则移除 enum 属性
                // c. Gemini Protobuf 约束 Schema.enum: only allowed for STRING type，因此包含有效 enum 的字段其 type 必须归一化为 string
                let mut has_valid_enum = false;
                if let Some(enum_val) = map.get_mut("enum") {
                    if let Value::Array(arr) = enum_val {
                        for item in arr.iter_mut() {
                            if !item.is_string() {
                                *item = Value::String(if item.is_null() {
                                    "null".to_string()
                                } else {
                                    item.to_string()
                                });
                            }
                        }
                        // 剔除空字符串元素
                        arr.retain(|item| item.as_str().map(|s| !s.is_empty()).unwrap_or(false));
                        has_valid_enum = !arr.is_empty();
                    }
                }
                if let Some(Value::Array(arr)) = map.get("enum") {
                    if arr.is_empty() {
                        map.remove("enum");
                    }
                }
                if has_valid_enum {
                    map.insert("type".to_string(), Value::String("string".to_string()));
                }

                // 10. [FIX #3682] Gemini Protobuf 终态铁律守卫 A：所有终态为 ARRAY 的节点必须持有 items
                // 无论前面经过了 anyOf 合并、type 联合解包还是属性清洗，杜绝任何无 items 裸数组透传导致 400 INVALID_ARGUMENT
                let final_is_array = map
                    .get("type")
                    .and_then(Value::as_str)
                    .map(|t| t.eq_ignore_ascii_case("array"))
                    .unwrap_or(false);
                if final_is_array && !map.contains_key("items") {
                    map.insert("items".to_string(), json!({ "type": "string" }));
                }

                // 11. [FIX #4001] Gemini Protobuf 终态铁律守卫 B：
                // Google 校验约束: field predicate failed: $type == Type.ARRAY
                // 任何持有 items 属性的节点，其 type 必须明确且仅为 "array"！
                // 针对嵌套多维数组中中间层 items 缺失 type 声明、或误写为非 array 类型的场景，强制补齐/归一化为 "array"。
                if map.contains_key("items") {
                    let type_matches_array = map
                        .get("type")
                        .and_then(Value::as_str)
                        .map(|t| t.eq_ignore_ascii_case("array"))
                        .unwrap_or(false);
                    if !type_matches_array {
                        map.insert("type".to_string(), Value::String("array".to_string()));
                    }
                }
            }
        }
        Value::Array(arr) => {
            // [FIX] 递归清理数组中的每个元素
            // 这确保了所有数组类型的值（包括但不限于 anyOf、oneOf、items、enum 等）都会被递归处理
            for item in arr.iter_mut() {
                clean_json_schema_recursive(item, is_schema_node, depth + 1);
            }
        }
        _ => {}
    }

    is_effectively_nullable
}

/// [NEW] 合并 allOf 数组中的所有子 Schema
fn merge_all_of(map: &mut serde_json::Map<String, Value>) {
    if let Some(Value::Array(all_of)) = map.remove("allOf") {
        let mut merged_properties = serde_json::Map::new();
        let mut merged_required = std::collections::HashSet::new();
        let mut other_fields = serde_json::Map::new();

        for sub_schema in all_of {
            if let Value::Object(sub_map) = sub_schema {
                // 合并属性
                if let Some(Value::Object(props)) = sub_map.get("properties") {
                    for (k, v) in props {
                        merged_properties.insert(k.clone(), v.clone());
                    }
                }

                // 合并 required
                if let Some(Value::Array(reqs)) = sub_map.get("required") {
                    for req in reqs {
                        if let Some(s) = req.as_str() {
                            merged_required.insert(s.to_string());
                        }
                    }
                }

                // 合并其余字段 (第一个出现的胜出)
                for (k, v) in sub_map {
                    if k != "properties"
                        && k != "required"
                        && k != "allOf"
                        && !other_fields.contains_key(&k)
                    {
                        other_fields.insert(k, v);
                    }
                }
            }
        }

        // 应用合并后的字段
        for (k, v) in other_fields {
            if !map.contains_key(&k) {
                map.insert(k, v);
            }
        }

        if !merged_properties.is_empty() {
            let existing_props = map
                .entry("properties".to_string())
                .or_insert_with(|| Value::Object(serde_json::Map::new()));
            if let Value::Object(existing_map) = existing_props {
                for (k, v) in merged_properties {
                    existing_map.entry(k).or_insert(v);
                }
            }
        }

        if !merged_required.is_empty() {
            let existing_reqs = map
                .entry("required".to_string())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Value::Array(req_arr) = existing_reqs {
                let mut current_reqs: std::collections::HashSet<String> = req_arr
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect();
                for req in merged_required {
                    if current_reqs.insert(req.clone()) {
                        req_arr.push(Value::String(req));
                    }
                }
            }
        }
    }
}

/// [NEW] 计算 Schema 分支的复杂度得分 (用于 anyOf/oneOf 择优)
/// 评分标准: Object (3) > Array (2) > Scalar (1) > Null (0)
fn score_schema_option(val: &Value) -> i32 {
    if let Value::Object(obj) = val {
        if obj.contains_key("properties")
            || obj.get("type").and_then(|t| t.as_str()) == Some("object")
        {
            return 3;
        }
        if obj.contains_key("items") || obj.get("type").and_then(|t| t.as_str()) == Some("array") {
            return 2;
        }
        if let Some(type_str) = obj.get("type").and_then(|t| t.as_str()) {
            if type_str != "null" {
                return 1;
            }
        }
    }
    0
}

/// 从 anyOf/oneOf 联合类型数组中选取最佳非 null Schema 分支
fn extract_best_schema_from_union(union_array: &[Value]) -> Option<Value> {
    let mut best_option: Option<&Value> = None;
    let mut best_score = -1;

    for item in union_array {
        let score = score_schema_option(item);
        if score > best_score {
            best_score = score;
            best_option = Some(item);
        }
    }

    best_option.cloned()
}

/// Merge a union whose branches are all object schemas (at least two of them) into one
/// object schema, instead of keeping a single branch.
///
/// - `properties`: union of every branch's properties (first definition wins). For a property
///   defined in several branches, `enum` values are unioned when every definition has an
///   `enum` (this keeps every value of a discriminator such as `action`); if any definition
///   is unconstrained, the merged property is unconstrained too.
/// - `required`: only fields required by every branch.
///
/// Returns `None` unless every branch is an object, so nullable (`T | null`) and mixed-type
/// unions keep the existing best-branch selection. Branches arrive already cleaned, so a
/// `{"type": "null"}` branch has been rewritten to a non-object type by then.
fn merge_object_union_branches(union_array: &[Value]) -> Option<Value> {
    if union_array.len() < 2 || !union_array.iter().all(|b| score_schema_option(b) == 3) {
        return None;
    }

    let mut properties = serde_json::Map::new();
    let mut required: Option<Vec<Value>> = None;

    for branch in union_array {
        if let Some(props) = branch.get("properties").and_then(|p| p.as_object()) {
            for (name, schema) in props {
                match properties.get_mut(name) {
                    None => {
                        properties.insert(name.clone(), schema.clone());
                    }
                    // The merged property accepts the union of what each branch accepts:
                    // union the enums when every definition has one, otherwise leave it
                    // unconstrained (never narrow a free field to another branch's enum).
                    Some(existing) => match schema.get("enum").and_then(Value::as_array) {
                        Some(new_enum) => {
                            if let Some(existing_enum) =
                                existing.get_mut("enum").and_then(Value::as_array_mut)
                            {
                                for v in new_enum {
                                    if !existing_enum.contains(v) {
                                        existing_enum.push(v.clone());
                                    }
                                }
                            }
                        }
                        None => {
                            if let Some(existing_obj) = existing.as_object_mut() {
                                existing_obj.remove("enum");
                            }
                        }
                    },
                }
            }
        }
        let branch_required: Vec<Value> = branch
            .get("required")
            .and_then(|r| r.as_array())
            .cloned()
            .unwrap_or_default();
        required = Some(match required {
            None => branch_required,
            Some(acc) => acc
                .into_iter()
                .filter(|r| branch_required.contains(r))
                .collect(),
        });
    }

    let mut merged = serde_json::Map::new();
    merged.insert("type".to_string(), Value::String("object".to_string()));
    merged.insert("properties".to_string(), Value::Object(properties));
    if let Some(req) = required.filter(|r| !r.is_empty()) {
        merged.insert("required".to_string(), Value::Array(req));
    }
    Some(Value::Object(merged))
}

/// 修正工具调用参数的类型，使其符合 schema 定义
///
/// 根据 schema 中的 type 定义，自动转换参数值的类型：
/// - "123" → 123 (string → number/integer)
/// - "true" → true (string → boolean)
/// - 123 → "123" (number → string)
///
/// # Arguments
/// * `args` - 工具调用的参数对象 (会被原地修改)
/// * `schema` - 工具的参数 schema 定义 (通常是 parameters 对象)
pub fn fix_tool_call_args(args: &mut Value, schema: &Value) {
    if let Some(properties) = schema.get("properties").and_then(|p| p.as_object()) {
        if let Some(args_obj) = args.as_object_mut() {
            for (key, value) in args_obj.iter_mut() {
                if let Some(prop_schema) = properties.get(key) {
                    fix_single_arg_recursive(value, prop_schema);
                }
            }
        }
    }
}

/// 递归修正单个参数的类型
fn fix_single_arg_recursive(value: &mut Value, schema: &Value) {
    // 1. 处理嵌套对象 (properties)
    if let Some(nested_props) = schema.get("properties").and_then(|p| p.as_object()) {
        if let Some(value_obj) = value.as_object_mut() {
            for (key, nested_value) in value_obj.iter_mut() {
                if let Some(nested_schema) = nested_props.get(key) {
                    fix_single_arg_recursive(nested_value, nested_schema);
                }
            }
        }
        return;
    }

    // 2. 处理数组 (items)
    let schema_type = schema
        .get("type")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_lowercase();
    if schema_type == "array" {
        if let Some(items_schema) = schema.get("items") {
            if let Some(arr) = value.as_array_mut() {
                for item in arr {
                    fix_single_arg_recursive(item, items_schema);
                }
            }
        }
        return;
    }

    // 3. 处理基础类型修正
    match schema_type.as_str() {
        "number" | "integer" => {
            // 字符串 → 数字
            if let Some(s) = value.as_str() {
                // [SAFETY] 保护具有前导零的版本号或代码 (如 "01", "007")，不应转为数字
                if s.starts_with('0') && s.len() > 1 && !s.starts_with("0.") {
                    return;
                }

                // 优先尝试解析为整数
                if let Ok(i) = s.parse::<i64>() {
                    *value = Value::Number(serde_json::Number::from(i));
                } else if let Ok(f) = s.parse::<f64>() {
                    if let Some(n) = serde_json::Number::from_f64(f) {
                        *value = Value::Number(n);
                    }
                }
            }
        }
        "boolean" => {
            // 字符串 → 布尔
            if let Some(s) = value.as_str() {
                match s.to_lowercase().as_str() {
                    "true" | "1" | "yes" | "on" => *value = Value::Bool(true),
                    "false" | "0" | "no" | "off" => *value = Value::Bool(false),
                    _ => {}
                }
            } else if let Some(n) = value.as_i64() {
                // 数字 1/0 -> 布尔
                if n == 1 {
                    *value = Value::Bool(true);
                } else if n == 0 {
                    *value = Value::Bool(false);
                }
            }
        }
        "string" => {
            // 非字符串 → 字符串 (防止客户端误传数字给文本字段)
            if !value.is_string() && !value.is_null() && !value.is_object() && !value.is_array() {
                *value = Value::String(value.to_string());
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_drops_boolean_subschemas() {
        // JSON Schema permits boolean sub-schemas (`prop: true|false`), but Gemini's
        // Schema proto rejects a non-object property value with HTTP 400. They must be
        // stripped at every depth (including inside `items`).
        let mut schema = json!({
            "type": "object",
            "properties": {
                "outer": {
                    "type": "object",
                    "properties": {
                        "forbidden": false,
                        "allowed": { "type": "string" }
                    },
                    "required": ["forbidden", "allowed"]
                },
                "list": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "nope": false,
                            "ok": { "type": "number" }
                        }
                    }
                }
            }
        });
        clean_json_schema(&mut schema);

        let outer_props = &schema["properties"]["outer"]["properties"];
        assert!(
            outer_props.get("forbidden").is_none(),
            "boolean sub-schema must be dropped"
        );
        assert!(
            outer_props["allowed"].is_object(),
            "valid sibling must survive"
        );

        let item_props = &schema["properties"]["list"]["items"]["properties"];
        assert!(
            item_props.get("nope").is_none(),
            "nested boolean sub-schema must be dropped"
        );
        assert!(item_props["ok"].is_object());

        let req = schema["properties"]["outer"]["required"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(req.iter().all(|r| r.as_str() != Some("forbidden")));
    }

    #[test]
    fn test_non_object_properties_normalized_to_empty_object() {
        let mut schema_null = json!({
            "type": "object",
            "properties": null,
            "required": ["foo"]
        });
        clean_json_schema(&mut schema_null);
        assert!(schema_null["properties"].is_object());
        assert_eq!(schema_null["properties"].as_object().unwrap().len(), 0);
        assert!(schema_null.get("required").is_none());

        let mut schema_array = json!({
            "type": "object",
            "properties": ["a", "b"],
            "required": ["a"]
        });
        clean_json_schema(&mut schema_array);
        assert!(schema_array["properties"].is_object());
        assert_eq!(schema_array["properties"].as_object().unwrap().len(), 0);
        assert!(schema_array.get("required").is_none());

        let mut schema_bool = json!({
            "type": "object",
            "properties": false
        });
        clean_json_schema(&mut schema_bool);
        assert!(schema_bool["properties"].is_object());
        assert_eq!(schema_bool["properties"].as_object().unwrap().len(), 0);
    }
    #[test]
    fn test_clean_json_schema_draft_2020_12() {
        let mut schema = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "properties": {
                "location": {
                    "type": "string",
                    "description": "The city and state, e.g. San Francisco, CA",
                    "minLength": 1,
                    "format": "city"
                },
                // 模拟属性名冲突：pattern 是一个 Object 属性，不应被移除
                "pattern": {
                    "type": "object",
                    "properties": {
                        "regex": {
                            "type": "string",
                            "description": "Regex pattern",
                            "pattern": "^[a-z]+$"
                        }
                    }
                },
                "unit": {
                    "type": ["string", "null"],
                    "default": "celsius"
                }
            },
            "required": ["location"]
        });

        clean_json_schema(&mut schema);

        // 1. 验证类型保持小写
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["properties"]["location"]["type"], "string");

        // 2. 验证非标准约束字段被安全移除，且描述保持纯透传不被篡改
        assert!(schema["properties"]["location"].get("minLength").is_none());
        assert!(schema["properties"]["location"].get("format").is_none());
        assert_eq!(
            schema["properties"]["location"]["description"],
            "The city and state, e.g. San Francisco, CA"
        );

        // 3. 验证名为 "pattern" 的属性未被误删
        assert!(schema["properties"].get("pattern").is_some());
        assert_eq!(schema["properties"]["pattern"]["type"], "object");

        // 4. 验证内部的 pattern 校验字段被移除，且描述保持原样
        assert!(schema["properties"]["pattern"]["properties"]["regex"]
            .get("pattern")
            .is_none());
        assert_eq!(
            schema["properties"]["pattern"]["properties"]["regex"]["description"],
            "Regex pattern"
        );

        // 5. 验证联合类型被降级为单一类型 (Protobuf 兼容性)
        assert_eq!(schema["properties"]["unit"]["type"], "string");

        // 6. 验证元数据字段被移除
        assert!(schema.get("$schema").is_none());
    }

    #[test]
    fn test_type_fallback() {
        // Test ["string", "null"] -> "string"
        let mut s1 = json!({"type": ["string", "null"]});
        clean_json_schema(&mut s1);
        assert_eq!(s1["type"], "string");

        // Test ["integer", "null"] -> "integer" (and lowercase check if needed, though usually integer)
        let mut s2 = json!({"type": ["integer", "null"]});
        clean_json_schema(&mut s2);
        assert_eq!(s2["type"], "integer");
    }

    #[test]
    fn test_flatten_refs() {
        let mut schema = json!({
            "$defs": {
                "Address": {
                    "type": "object",
                    "properties": {
                        "city": { "type": "string" }
                    }
                }
            },
            "properties": {
                "home": { "$ref": "#/$defs/Address" }
            }
        });

        clean_json_schema(&mut schema);

        // 验证引用被展开且类型转为小写
        assert_eq!(schema["properties"]["home"]["type"], "object");
        assert_eq!(
            schema["properties"]["home"]["properties"]["city"]["type"],
            "string"
        );
    }

    #[test]
    fn test_clean_json_schema_missing_required() {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "existing_prop": { "type": "string" }
            },
            "required": ["existing_prop", "missing_prop"]
        });

        clean_json_schema(&mut schema);

        // 验证 missing_prop 被从 required 中移除
        let required = schema["required"].as_array().unwrap();
        assert_eq!(required.len(), 1);
        assert_eq!(required[0].as_str().unwrap(), "existing_prop");
    }

    // [NEW TEST] 验证 anyOf 类型提取
    #[test]
    fn test_anyof_type_extraction() {
        // 测试 FastMCP 风格的 Optional[str] schema
        let mut schema = json!({
            "type": "object",
            "properties": {
                "testo": {
                    "anyOf": [
                        {"type": "string"},
                        {"type": "null"}
                    ],
                    "default": null,
                    "title": "Testo"
                },
                "importo": {
                    "anyOf": [
                        {"type": "number"},
                        {"type": "null"}
                    ],
                    "default": null,
                    "title": "Importo"
                },
                "attivo": {
                    "type": "boolean",
                    "title": "Attivo"
                }
            }
        });

        clean_json_schema(&mut schema);

        // 验证 anyOf 被移除
        assert!(schema["properties"]["testo"].get("anyOf").is_none());
        assert!(schema["properties"]["importo"].get("anyOf").is_none());

        // 验证 type 被正确提取
        assert_eq!(schema["properties"]["testo"]["type"], "string");
        assert_eq!(schema["properties"]["importo"]["type"], "number");
        assert_eq!(schema["properties"]["attivo"]["type"], "boolean");

        // 验证 default 被移除 (白名单之外)
        assert!(schema["properties"]["testo"].get("default").is_none());
    }

    // [NEW TEST] 验证 oneOf 类型提取
    #[test]
    fn test_oneof_type_extraction() {
        let mut schema = json!({
            "properties": {
                "value": {
                    "oneOf": [
                        {"type": "integer"},
                        {"type": "null"}
                    ]
                }
            }
        });

        clean_json_schema(&mut schema);

        assert!(schema["properties"]["value"].get("oneOf").is_none());
        assert_eq!(schema["properties"]["value"]["type"], "integer");
    }

    // [NEW TEST] 验证已有 type 不被覆盖
    #[test]
    fn test_existing_type_preserved() {
        let mut schema = json!({
            "properties": {
                "name": {
                    "type": "string",
                    "anyOf": [
                        {"type": "number"}
                    ]
                }
            }
        });

        clean_json_schema(&mut schema);

        // type 已存在，不应被 anyOf 中的类型覆盖
        assert_eq!(schema["properties"]["name"]["type"], "string");
        assert!(schema["properties"]["name"].get("anyOf").is_none());
    }

    #[test]
    fn test_discriminated_object_union_merged() {
        // One object branch per `action` (array items), as sent by agent tool schemas.
        let mut schema = json!({
            "type": "object",
            "properties": {
                "operations": {
                    "type": "array",
                    "items": {
                        "anyOf": [
                            {
                                "type": "object",
                                "additionalProperties": false,
                                "properties": {
                                    "name": { "type": "string" },
                                    "action": { "type": "string", "enum": ["create"] },
                                    "content": { "type": "string" }
                                },
                                "required": ["name", "action", "content"]
                            },
                            {
                                "type": "object",
                                "additionalProperties": false,
                                "properties": {
                                    "name": { "type": "string" },
                                    "action": { "type": "string", "enum": ["patch"] },
                                    "old_string": { "type": "string" },
                                    "new_string": { "type": "string" }
                                },
                                "required": ["name", "action", "old_string", "new_string"]
                            },
                            {
                                "type": "object",
                                "additionalProperties": false,
                                "properties": {
                                    "name": { "type": "string" },
                                    "action": { "type": "string", "enum": ["delete"] }
                                },
                                "required": ["name", "action"]
                            }
                        ]
                    }
                }
            },
            "required": ["operations"]
        });

        clean_json_schema(&mut schema);

        let items = &schema["properties"]["operations"]["items"];
        assert!(items.get("anyOf").is_none());
        assert_eq!(items["type"], "object");

        let actions: Vec<&str> = items["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(actions, vec!["create", "patch", "delete"]);

        for field in ["name", "action", "content", "old_string", "new_string"] {
            assert!(items["properties"].get(field).is_some(), "missing {field}");
        }

        let required: Vec<&str> = items["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(required, vec!["name", "action"]);
    }

    #[test]
    fn test_object_union_merge_never_narrows_free_field() {
        // A free string in one branch must stay free, whichever branch comes first.
        for branches in [
            json!([
                { "type": "object", "properties": { "mode": { "type": "string" } } },
                { "type": "object", "properties": { "mode": { "type": "string", "enum": ["patch"] } } }
            ]),
            json!([
                { "type": "object", "properties": { "mode": { "type": "string", "enum": ["patch"] } } },
                { "type": "object", "properties": { "mode": { "type": "string" } } }
            ]),
        ] {
            let mut schema = json!({
                "type": "object",
                "properties": { "op": { "anyOf": branches } }
            });

            clean_json_schema(&mut schema);

            let mode = &schema["properties"]["op"]["properties"]["mode"];
            assert_eq!(mode["type"], "string");
            assert!(
                mode.get("enum").is_none(),
                "free field was narrowed: {mode}"
            );
        }
    }

    // [NEW TEST] 验证 Issue #815: anyOf 内部属性不丢失
    #[test]
    fn test_issue_815_anyof_properties_preserved() {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "config": {
                    "anyOf": [
                        {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string" },
                                "recursive": { "type": "boolean" }
                            },
                            "required": ["path"]
                        },
                        { "type": "null" }
                    ]
                }
            }
        });

        clean_json_schema(&mut schema);

        let config = &schema["properties"]["config"];

        // 1. 验证类型被提取
        assert_eq!(config["type"], "object");

        // 2. 验证 anyOf 内部的 properties 被合并上来了
        assert!(config.get("properties").is_some());
        assert_eq!(config["properties"]["path"]["type"], "string");
        assert_eq!(config["properties"]["recursive"]["type"], "boolean");

        // 3. 验证 required 被合并上来了
        let req = config["required"].as_array().unwrap();
        assert!(req.iter().any(|v| v == "path"));

        // 4. 验证 anyOf 字段本身被移除
        assert!(config.get("anyOf").is_none());

        // 5. 验证没有因为“空”而注入 reason (因为我们保留了属性)
        assert!(config["properties"].get("reason").is_none());
    }

    // [NEW TEST] 验证安全检查：不应处理非 Schema 对象（保护工具调用）
    #[test]
    fn test_clean_json_schema_on_non_schema_object() {
        // 模拟包含 description、command、type 等常规业务字段的运行时工具调用对象
        let mut tool_call = json!({
            "functionCall": {
                "name": "run_command",
                "args": {
                    "description": "Run: git status",
                    "command": "git status",
                    "shell": "default"
                },
                "id": "call_123"
            }
        });

        // 调用清洗逻辑
        clean_json_schema(&mut tool_call);

        // 验证：非 Schema 字段与运行时实参绝对不应被剥离，command 与 description 必须同时完好保留
        let fc = &tool_call["functionCall"];
        assert_eq!(fc["name"], "run_command");
        assert_eq!(fc["args"]["command"], "git status");
        assert_eq!(fc["args"]["description"], "Run: git status");
        assert_eq!(fc["args"]["shell"], "default");
        assert_eq!(fc["id"], "call_123");
    }

    // [NEW TEST] 验证 Nullable 处理
    #[test]
    fn test_nullable_handling_with_description() {
        let mut schema = json!({
            "type": ["string", "null"],
            "description": "User name"
        });

        clean_json_schema(&mut schema);

        // 验证 type 被降级，且描述被追加 (nullable)
        assert_eq!(schema["type"], "string");
        assert!(schema["description"]
            .as_str()
            .unwrap()
            .contains("User name"));
        assert!(schema["description"]
            .as_str()
            .unwrap()
            .contains("(nullable)"));
    }

    // [NEW TEST] 验证 anyOf 内部的 propertyNames 被移除
    #[test]
    fn test_clean_anyof_with_propertynames() {
        let mut schema = json!({
            "properties": {
                "config": {
                    "anyOf": [
                        {
                            "type": "object",
                            "propertyNames": {"pattern": "^[a-z]+$"},
                            "properties": {
                                "key": {"type": "string"}
                            }
                        },
                        {"type": "null"}
                    ]
                }
            }
        });

        clean_json_schema(&mut schema);

        // 验证 anyOf 被移除（已被合并）
        let config = &schema["properties"]["config"];
        assert!(config.get("anyOf").is_none());

        // 验证 propertyNames 被移除
        assert!(config.get("propertyNames").is_none());

        // 验证合并后的 properties 存在且没有 propertyNames
        assert!(config.get("properties").is_some());
        assert_eq!(config["properties"]["key"]["type"], "string");
    }

    // [NEW TEST] 验证 items 数组中的 const 被移除
    #[test]
    fn test_clean_items_array_with_const() {
        let mut schema = json!({
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "status": {
                        "const": "active",
                        "type": "string"
                    }
                }
            }
        });

        clean_json_schema(&mut schema);

        // 验证 const 被移除
        let status = &schema["items"]["properties"]["status"];
        assert!(status.get("const").is_none());

        // 验证 type 仍然存在
        assert_eq!(status["type"], "string");
    }

    // [NEW TEST] 验证多层嵌套数组的清理
    #[test]
    fn test_deep_nested_array_cleaning() {
        let mut schema = json!({
            "properties": {
                "data": {
                    "anyOf": [
                        {
                            "type": "array",
                            "items": {
                                "anyOf": [
                                    {
                                        "type": "object",
                                        "propertyNames": {"maxLength": 10},
                                        "const": "test",
                                        "properties": {
                                            "name": {"type": "string"}
                                        }
                                    },
                                    {"type": "null"}
                                ]
                            }
                        }
                    ]
                }
            }
        });

        clean_json_schema(&mut schema);

        // 验证深层嵌套的非法字段都被移除
        let data = &schema["properties"]["data"];

        // anyOf 应该被合并移除
        assert!(data.get("anyOf").is_none());

        // 验证没有 propertyNames 和 const 逃逸到顶层
        assert!(data.get("propertyNames").is_none());
        assert!(data.get("const").is_none());

        // 验证结构被正确保留
        assert_eq!(data["type"], "array");
        if let Some(items) = data.get("items") {
            // items 内部的 anyOf 也应该被合并
            assert!(items.get("anyOf").is_none());
            assert!(items.get("propertyNames").is_none());
            assert!(items.get("const").is_none());
        }
    }

    #[test]
    fn test_fix_tool_call_args() {
        let mut args = serde_json::json!({
            "port": "8080",
            "enabled": "true",
            "timeout": "5.5",
            "metadata": {
                "retry": "3"
            },
            "tags": ["1", "2"]
        });

        let schema = serde_json::json!({
            "properties": {
                "port": { "type": "integer" },
                "enabled": { "type": "boolean" },
                "timeout": { "type": "number" },
                "metadata": {
                    "type": "object",
                    "properties": {
                        "retry": { "type": "integer" }
                    }
                },
                "tags": {
                    "type": "array",
                    "items": { "type": "integer" }
                }
            }
        });

        fix_tool_call_args(&mut args, &schema);

        assert_eq!(args["port"], 8080);
        assert_eq!(args["enabled"], true);
        assert_eq!(args["timeout"], 5.5);
        assert_eq!(args["metadata"]["retry"], 3);
        assert_eq!(args["tags"], serde_json::json!([1, 2]));
    }

    #[test]
    fn test_fix_tool_call_args_protection() {
        let mut args = serde_json::json!({
            "version": "01.0",
            "code": "007"
        });

        let schema = serde_json::json!({
            "properties": {
                "version": { "type": "number" },
                "code": { "type": "integer" }
            }
        });

        fix_tool_call_args(&mut args, &schema);

        // 应保留字符串以防破坏语义
        assert_eq!(args["version"], "01.0");
        assert_eq!(args["code"], "007");
    }

    // [NEW TEST #952] 验证嵌套层级的 $defs 能被正确收集和展开
    #[test]
    fn test_nested_defs_flattening() {
        // MCP 工具常常将 $defs 嵌套在 properties 内部，而非根层级
        let mut schema = json!({
            "type": "object",
            "properties": {
                "config": {
                    "$defs": {
                        "Address": {
                            "type": "object",
                            "properties": {
                                "city": { "type": "string" },
                                "zip": { "type": "string" }
                            }
                        }
                    },
                    "type": "object",
                    "properties": {
                        "home": { "$ref": "#/$defs/Address" },
                        "work": { "$ref": "#/$defs/Address" }
                    }
                }
            }
        });

        clean_json_schema(&mut schema);

        // 验证嵌套的 $ref 被正确解析
        let home = &schema["properties"]["config"]["properties"]["home"];
        assert_eq!(
            home["type"], "object",
            "home should have type 'object' from resolved $ref"
        );
        assert_eq!(
            home["properties"]["city"]["type"], "string",
            "home.properties.city should exist from resolved Address"
        );

        // 验证没有残留的 $ref
        assert!(
            home.get("$ref").is_none(),
            "home should not have orphan $ref"
        );

        // 验证 work 也被正确解析
        let work = &schema["properties"]["config"]["properties"]["work"];
        assert_eq!(work["type"], "object");
        assert!(work.get("$ref").is_none());
    }

    // [NEW TEST #952] 验证无法解析的 $ref 被优雅降级
    #[test]
    fn test_unresolved_ref_fallback() {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "external": { "$ref": "https://example.com/schemas/External.json" },
                "missing": { "$ref": "#/$defs/NonExistent" }
            }
        });

        clean_json_schema(&mut schema);

        // 验证外部引用被降级为 string 类型
        let external = &schema["properties"]["external"];
        assert_eq!(
            external["type"], "string",
            "unresolved external $ref should fallback to string"
        );
        assert!(
            external["description"]
                .as_str()
                .unwrap()
                .contains("Unresolved $ref"),
            "description should contain unresolved $ref hint"
        );

        // 验证内部缺失引用也被降级
        let missing = &schema["properties"]["missing"];
        assert_eq!(missing["type"], "string");
        assert!(missing["description"]
            .as_str()
            .unwrap()
            .contains("NonExistent"));
    }

    // [NEW TEST #952] 验证深层嵌套的多级 $defs 都能被收集
    #[test]
    fn test_deeply_nested_multi_level_defs() {
        let mut schema = json!({
            "type": "object",
            "$defs": {
                "RootDef": { "type": "integer" }
            },
            "properties": {
                "level1": {
                    "type": "object",
                    "$defs": {
                        "Level1Def": { "type": "boolean" }
                    },
                    "properties": {
                        "level2": {
                            "type": "object",
                            "$defs": {
                                "Level2Def": { "type": "number" }
                            },
                            "properties": {
                                "useRoot": { "$ref": "#/$defs/RootDef" },
                                "useLevel1": { "$ref": "#/$defs/Level1Def" },
                                "useLevel2": { "$ref": "#/$defs/Level2Def" }
                            }
                        }
                    }
                }
            }
        });

        clean_json_schema(&mut schema);

        let level2_props = &schema["properties"]["level1"]["properties"]["level2"]["properties"];

        // 验证所有层级的 $defs 都被正确解析
        assert_eq!(
            level2_props["useRoot"]["type"], "integer",
            "RootDef should resolve"
        );
        assert_eq!(
            level2_props["useLevel1"]["type"], "boolean",
            "Level1Def should resolve"
        );
        assert_eq!(
            level2_props["useLevel2"]["type"], "number",
            "Level2Def should resolve"
        );

        // 验证没有残留 $ref
        assert!(level2_props["useRoot"].get("$ref").is_none());
        assert!(level2_props["useLevel1"].get("$ref").is_none());
        assert!(level2_props["useLevel2"].get("$ref").is_none());
    }

    // [NEW TEST] 验证对非标准字段（如 cornerRadius）的清洗和启发式修复
    #[test]
    fn test_non_standard_field_cleaning_and_healing() {
        let mut schema = json!({
            "type": "array",
            "items": {
                "cornerRadius": { "type": "number" },
                "fillColor": { "type": "string" }
            }
        });

        clean_json_schema(&mut schema);

        // 验证 items 中的非标准字段被移动到了 properties 内部，并增加了 type: object
        let items = &schema["items"];
        assert_eq!(
            items["type"], "object",
            "Malformed items should be healed to type object"
        );
        assert!(
            items.get("properties").is_some(),
            "Malformed items should have properties object"
        );
        assert_eq!(items["properties"]["cornerRadius"]["type"], "number");
        assert_eq!(items["properties"]["fillColor"]["type"], "string");

        // 验证原始字段已从 items 顶层移除（白名单过滤）
        assert!(items.get("cornerRadius").is_none());
        assert!(items.get("fillColor").is_none());
    }

    // [NEW TEST] 验证隐式 Array (只有 items) 和隐式 Object (只有 properties) 的处理
    #[test]
    fn test_implicit_type_injection() {
        let mut schema = json!({
            "properties": {
                "values": {
                    "items": {
                        "cornerRadius": { "type": "number" }
                    }
                }
            }
        });

        clean_json_schema(&mut schema);

        // 验证 values 被注入了 type: array
        assert_eq!(schema["properties"]["values"]["type"], "array");

        // 验证 items 被启发式修复为 type: object 并包含 properties
        let items = &schema["properties"]["values"]["items"];
        assert_eq!(items["type"], "object");
        assert!(items["properties"].get("cornerRadius").is_some());
    }

    #[test]
    fn test_gemini_strict_validation_injection() {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "patterns": {
                    "items": {
                        "properties": {
                            "type": {
                                "enum": ["A", "B"]
                            }
                        }
                    }
                },
                "nested_props": {
                    "properties": {
                        "foo": { "type": "string" }
                    }
                }
            }
        });

        clean_json_schema(&mut schema);

        // 验证 enum 自动补全了 type: string
        let type_node = &schema["properties"]["patterns"]["items"]["properties"]["type"];
        assert_eq!(type_node["type"], "string");
        assert!(type_node.get("enum").is_some());

        // 验证 嵌套 properties 自动补全了 type: object
        assert_eq!(schema["properties"]["nested_props"]["type"], "object");

        // 验证 patterns 自动补全了 type: array
        assert_eq!(schema["properties"]["patterns"]["type"], "array");
    }
    #[test]
    fn test_malformed_items_as_properties() {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "config": {
                    "type": "object",
                    "items": {
                        "color": { "type": "string" },
                        "size": { "type": "number" }
                    }
                }
            }
        });

        clean_json_schema(&mut schema);

        // 验证 items 被移除并转换为 properties
        let config = &schema["properties"]["config"];
        assert!(config.get("items").is_none());
        assert_eq!(config["properties"]["color"]["type"], "string");
        assert_eq!(config["properties"]["size"]["type"], "number");
        assert_eq!(config["type"], "object");
    }

    #[test]
    fn test_circular_ref_flattening() {
        // 模拟循环引用：A -> B, B -> A
        let mut schema = json!({
            "$defs": {
                "A": {
                    "type": "object",
                    "properties": {
                        "toB": { "$ref": "#/$defs/B" }
                    }
                },
                "B": {
                    "type": "object",
                    "properties": {
                        "toA": { "$ref": "#/$defs/A" }
                    }
                }
            },
            "properties": {
                "start": { "$ref": "#/$defs/A" }
            }
        });

        // 如果没有深度限制，这里会发生栈溢出
        // 有了深度限制，它应该能正常返回（尽管展开是不完整的）
        clean_json_schema(&mut schema);

        // 验证基本结构保留，没有崩溃
        assert_eq!(schema["properties"]["start"]["type"], "object");
        assert!(schema["properties"]["start"]["properties"]
            .get("toB")
            .is_some());
    }

    #[test]
    fn test_any_of_best_branch_selection() {
        let mut schema = json!({
            "anyOf": [
                { "type": "string" },
                { "type": "object", "properties": { "foo": { "type": "string" } } },
                { "type": "null" }
            ]
        });

        clean_json_schema(&mut schema);

        // 验证选择了分数最高的 Object 分支
        assert_eq!(schema["type"], "object");
        assert!(schema.get("properties").is_some());
        assert_eq!(schema["properties"]["foo"]["type"], "string");
    }

    #[test]
    fn test_issue_3327_const_normalization() {
        // 场景 1: 基础 const 转换
        let mut schema1 = json!({
            "type": "object",
            "properties": {
                "action_type": {
                    "const": "element"
                },
                "count": {
                    "const": 5
                },
                "enabled": {
                    "const": true
                }
            }
        });

        clean_json_schema(&mut schema1);

        assert_eq!(schema1["properties"]["action_type"]["type"], "string");
        assert_eq!(
            schema1["properties"]["action_type"]["enum"],
            json!(["element"])
        );
        assert!(schema1["properties"]["action_type"].get("const").is_none());

        assert_eq!(schema1["properties"]["count"]["type"], "string");
        assert_eq!(schema1["properties"]["count"]["enum"], json!(["5"]));
        assert!(schema1["properties"]["count"].get("const").is_none());

        assert_eq!(schema1["properties"]["enabled"]["type"], "string");
        assert_eq!(schema1["properties"]["enabled"]["enum"], json!(["true"]));
        assert!(schema1["properties"]["enabled"].get("const").is_none());

        // 场景 2: ZCode Computer Use MCP 的 anyOf 联合嵌套包含 const
        let mut schema2 = json!({
            "type": "object",
            "properties": {
                "target": {
                    "anyOf": [
                        {
                            "type": "object",
                            "properties": {
                                "type": {
                                    "const": "element"
                                },
                                "state_id": {
                                    "type": "string"
                                },
                                "index": {
                                    "type": "integer"
                                }
                            },
                            "required": ["type", "state_id", "index"],
                            "additionalProperties": false
                        },
                        {
                            "type": "object",
                            "properties": {
                                "type": {
                                    "const": "coordinate"
                                },
                                "x": {
                                    "type": "integer"
                                },
                                "y": {
                                    "type": "integer"
                                }
                            },
                            "required": ["type", "x", "y"],
                            "additionalProperties": false
                        }
                    ]
                }
            }
        });

        clean_json_schema(&mut schema2);

        let target_props = &schema2["properties"]["target"]["properties"];
        assert!(target_props.get("type").is_some());
        assert_eq!(target_props["type"]["type"], "string");
        // Both object branches are merged: every discriminator value and field survives.
        assert_eq!(
            target_props["type"]["enum"],
            json!(["element", "coordinate"])
        );
        assert!(target_props["type"].get("const").is_none());
        for field in ["state_id", "index", "x", "y"] {
            assert!(target_props.get(field).is_some(), "missing {field}");
        }
        assert_eq!(schema2["properties"]["target"]["required"], json!(["type"]));

        // 验证没有非合法的 Schema 结构 (如 properties 嵌套了 "element" 标量字符串)
        assert!(target_props["type"].get("properties").is_none());
    }

    #[test]
    fn test_nested_array_without_items_gets_gemini_fallback() {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "object",
                    "properties": {
                        "where": {
                            "type": "array",
                            "items": { "type": "array" }
                        }
                    }
                }
            }
        });

        clean_json_schema(&mut schema);

        assert_eq!(
            schema["properties"]["query"]["properties"]["where"]["items"]["items"],
            json!({ "type": "string" })
        );
    }

    #[test]
    fn test_sanitize_description() {
        let multi_line = "This is a tool description\nwith multiple lines\r\nand   extra   spaces.";
        assert_eq!(sanitize_description(multi_line), multi_line);

        let overlong = "a".repeat(9000);
        let sanitized = sanitize_description(&overlong);
        assert!(sanitized.chars().count() <= MAX_DESCRIPTION_LENGTH);
        assert!(sanitized.ends_with("... [truncated]"));
    }

    #[test]
    fn test_clean_json_schema_ensures_properties_on_object() {
        let mut schema = json!({
            "type": "OBJECT",
            "description": "Some description\nwith newlines"
        });

        clean_json_schema(&mut schema);
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["properties"], json!({}));
        assert_eq!(schema["description"], "Some description\nwith newlines");
    }

    #[test]
    fn test_issue_2041_gemini_enum_string_and_non_empty_constraints() {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "safesearch": {
                    "type": "string",
                    "enum": ["", "moderate", "strict"]
                },
                "level": {
                    "type": "integer",
                    "enum": [1, 2, 3]
                },
                "active": {
                    "type": "boolean",
                    "enum": [true]
                },
                "empty_only": {
                    "type": "string",
                    "enum": [""]
                }
            }
        });

        clean_json_schema(&mut schema);

        // 1. 空字符串 enum 必须被剔除 (Gemini: Schema.enum[i]: cannot be empty)
        assert_eq!(
            schema["properties"]["safesearch"]["enum"],
            json!(["moderate", "strict"])
        );

        // 2. 剔除空字符串后若 enum 为空，则必须移除 enum 字段
        assert!(schema["properties"]["empty_only"].get("enum").is_none());

        // 3. 非 string 类型如果包含 enum，类型必须归一化为 string (Gemini: Schema.enum: only allowed for STRING type)
        assert_eq!(schema["properties"]["level"]["type"], "string");
        assert_eq!(
            schema["properties"]["level"]["enum"],
            json!(["1", "2", "3"])
        );

        assert_eq!(schema["properties"]["active"]["type"], "string");
        assert_eq!(schema["properties"]["active"]["enum"], json!(["true"]));
    }

    #[test]
    fn test_issue_3682_deeply_nested_schema_bare_array_fallback() {
        // [FIX #3682] 验证深度嵌套树结构中，位于深度 > 10 的裸数组 (无 items) 能被正确兜底注入 items
        fn build_mindmap_node(level: usize) -> Value {
            if level == 1 {
                json!({
                    "type": "object",
                    "properties": {
                        "children": { "type": "array" } // 裸数组，无 items
                    }
                })
            } else {
                json!({
                    "type": "object",
                    "properties": {
                        "children": {
                            "type": "array",
                            "items": build_mindmap_node(level - 1)
                        }
                    }
                })
            }
        }

        let mut schema = json!({
            "type": "object",
            "properties": {
                "root": build_mindmap_node(7)
            }
        });

        clean_json_schema(&mut schema);

        // 沿树遍历到最深层的 children 节点
        let mut curr = &schema["properties"]["root"];
        for _ in 1..7 {
            assert_eq!(curr["type"], "object");
            assert_eq!(curr["properties"]["children"]["type"], "array");
            curr = &curr["properties"]["children"]["items"];
        }

        // 最底层的 children 必须被补齐 items: { type: "string" }
        assert_eq!(curr["type"], "object");
        assert_eq!(curr["properties"]["children"]["type"], "array");
        assert_eq!(
            curr["properties"]["children"]["items"],
            json!({ "type": "string" })
        );
    }

    #[test]
    fn test_issue_3682_failsafe_fallback_beyond_max_recursion_depth() {
        // 构造超过 MAX_CLEAN_RECURSION_DEPTH (64) 的极端深层结构 (70 层)
        fn build_deep_chain(depth: usize) -> Value {
            if depth == 1 {
                json!({
                    "type": "array" // 裸数组
                })
            } else {
                json!({
                    "type": "object",
                    "properties": {
                        "next": build_deep_chain(depth - 1)
                    }
                })
            }
        }

        let mut schema = build_deep_chain(70);
        clean_json_schema(&mut schema);

        // 验证即便超过 64 层递归，迭代式的 apply_minimal_failsafe 也保障了最深层的裸 array 拥有 items 且无栈溢出
        let mut curr = &schema;
        for _ in 1..70 {
            curr = &curr["properties"]["next"];
        }
        assert_eq!(curr["type"], "array");
        assert_eq!(curr["items"], json!({ "type": "string" }));
    }

    #[test]
    fn test_issue_3690_cyclic_binary_tree_no_oom() {
        // [FIX #3690] 模拟带有分支因子 b=2 的递归二叉树 Schema。
        // 在修复前，未记录 active_refs 的 64 层递归会导致 2^64 指数级节点复制展开，数秒内耗尽 VPS 内存触发 OOM (SIGKILL 137)。
        // 修复后，活跃祖先检测必须在发现循环引用后立即安全降级并终结递归，且耗时小于 5ms。
        let mut schema = json!({
            "$defs": {
                "TreeNode": {
                    "type": "object",
                    "properties": {
                        "value": { "type": "string" },
                        "left": { "$ref": "#/$defs/TreeNode" },
                        "right": { "$ref": "#/$defs/TreeNode" }
                    }
                }
            },
            "type": "object",
            "properties": {
                "root": { "$ref": "#/$defs/TreeNode" }
            }
        });

        let start = std::time::Instant::now();
        clean_json_schema(&mut schema);
        let elapsed = start.elapsed();

        assert!(
            elapsed.as_millis() < 50,
            "Recursive schema flattening took too long: {:?}",
            elapsed
        );

        let root = &schema["properties"]["root"];
        assert_eq!(root["type"], "object");
        assert_eq!(root["properties"]["value"]["type"], "string");

        // 验证子节点的循环引用已被平滑降级，且标记了 Cyclic $ref 提示
        let left = &root["properties"]["left"];
        assert_eq!(left["type"], "object");
        assert!(
            left["description"]
                .as_str()
                .unwrap_or("")
                .contains("Cyclic $ref"),
            "Left child should contain Cyclic $ref hint in description"
        );

        let right = &root["properties"]["right"];
        assert_eq!(right["type"], "object");
        assert!(
            right["description"]
                .as_str()
                .unwrap_or("")
                .contains("Cyclic $ref"),
            "Right child should contain Cyclic $ref hint in description"
        );
    }

    fn count_nodes(value: &Value) -> usize {
        match value {
            Value::Object(map) => 1 + map.values().map(count_nodes).sum::<usize>(),
            Value::Array(arr) => 1 + arr.iter().map(count_nodes).sum::<usize>(),
            _ => 1,
        }
    }

    fn diamond_schema(levels: usize) -> Value {
        let mut defs = serde_json::Map::new();
        for i in 0..levels {
            defs.insert(
                format!("D{}", i),
                json!({
                    "type": "object",
                    "properties": {
                        "a": { "$ref": format!("#/$defs/D{}", i + 1) },
                        "b": { "$ref": format!("#/$defs/D{}", i + 1) }
                    }
                }),
            );
        }
        defs.insert(format!("D{}", levels), json!({ "type": "string" }));
        json!({
            "$defs": Value::Object(defs),
            "$ref": "#/$defs/D0"
        })
    }

    #[test]
    fn test_issue_4332_shared_definition_expands_fully() {
        // 普通共享定义被多个兄弟节点引用时应完整展开，不受预算影响。
        let mut schema = json!({
            "$defs": {
                "Address": {
                    "type": "object",
                    "properties": {
                        "city": { "type": "string" },
                        "zip": { "type": "string" }
                    },
                    "required": ["city"]
                }
            },
            "type": "object",
            "properties": {
                "home": { "$ref": "#/$defs/Address" },
                "work": { "$ref": "#/$defs/Address" },
                "billing": { "$ref": "#/$defs/Address" },
                "shipping": { "$ref": "#/$defs/Address" }
            }
        });
        clean_json_schema(&mut schema);
        for key in ["home", "work", "billing", "shipping"] {
            let node = &schema["properties"][key];
            assert_eq!(node["type"], "object", "{} should expand", key);
            assert_eq!(node["properties"]["city"]["type"], "string");
            assert_eq!(node["properties"]["zip"]["type"], "string");
            assert!(
                !node["description"]
                    .as_str()
                    .unwrap_or("")
                    .contains("budget"),
                "{} must not be degraded",
                key
            );
        }
    }

    #[test]
    fn test_issue_4332_diamond_refs_bounded_by_budget() {
        // 小规模固定上限：12 层菱形引用无预算时展开约 2^12 个叶子，
        // 预算 64 个节点时输出必须有界并出现降级提示。
        let mut schema = diamond_schema(12);
        clean_json_schema_with_ref_budget(&mut schema, 64);
        assert!(
            count_nodes(&schema) <= 256,
            "expanded schema must stay bounded, got {} nodes",
            count_nodes(&schema)
        );
        assert!(
            schema.to_string().contains("Ref expansion budget exceeded"),
            "budget degradation hint should be present"
        );
        assert!(!schema.to_string().contains("$ref"));
    }

    #[test]
    fn test_issue_4332_diamond_refs_bounded_at_default_budget() {
        // issue 原始构造：31 层菱形引用，默认预算下也不能指数膨胀。
        let mut schema = diamond_schema(30);
        clean_json_schema(&mut schema);
        assert!(
            count_nodes(&schema) <= MAX_REF_EXPANSION_NODES + 1024,
            "expanded schema must stay near the budget, got {} nodes",
            count_nodes(&schema)
        );
        assert!(schema.to_string().contains("Ref expansion budget exceeded"));
    }

    #[test]
    fn test_issue_4332_budget_charges_copied_size_not_expansion_count() {
        // 大定义引用两次：预算只够复制一次时，第二次必须在复制前被拦下。
        let mut props = serde_json::Map::new();
        for i in 0..40 {
            props.insert(format!("f{}", i), json!({ "type": "string" }));
        }
        let mut schema = json!({
            "$defs": {
                "Big": { "type": "object", "properties": Value::Object(props) }
            },
            "type": "object",
            "properties": {
                "first": { "$ref": "#/$defs/Big" },
                "second": { "$ref": "#/$defs/Big" }
            }
        });
        // Big 约 83 个节点，预算 100 只够一次完整复制。
        clean_json_schema_with_ref_budget(&mut schema, 100);
        assert_eq!(schema["properties"]["first"]["type"], "object");
        assert_eq!(
            schema["properties"]["first"]["properties"]
                .as_object()
                .unwrap()
                .len(),
            40
        );
        let second = &schema["properties"]["second"];
        assert_eq!(second["type"], "string");
        assert!(second["description"]
            .as_str()
            .unwrap_or("")
            .contains("Ref expansion budget exceeded"));
    }

    #[test]
    fn test_issue_4332_budget_is_per_conversion() {
        // 预算耗尽只影响本次转换，下一次请求重新计数。
        let mut hostile = diamond_schema(12);
        clean_json_schema_with_ref_budget(&mut hostile, 64);
        assert!(hostile
            .to_string()
            .contains("Ref expansion budget exceeded"));

        let mut normal = json!({
            "$defs": {
                "Address": {
                    "type": "object",
                    "properties": { "city": { "type": "string" } }
                }
            },
            "type": "object",
            "properties": {
                "home": { "$ref": "#/$defs/Address" },
                "work": { "$ref": "#/$defs/Address" }
            }
        });
        clean_json_schema_with_ref_budget(&mut normal, 64);
        assert_eq!(normal["properties"]["home"]["type"], "object");
        assert_eq!(
            normal["properties"]["work"]["properties"]["city"]["type"],
            "string"
        );
        assert!(!normal.to_string().contains("budget"));
    }

    #[test]
    fn test_issue_4332_cyclic_ref_still_terminates() {
        // 循环引用仍由 active_refs 终结，预算不改变既有降级。
        let mut schema = json!({
            "$defs": {
                "Node": {
                    "type": "object",
                    "properties": {
                        "value": { "type": "string" },
                        "next": { "$ref": "#/$defs/Node" }
                    }
                }
            },
            "type": "object",
            "properties": { "root": { "$ref": "#/$defs/Node" } }
        });
        clean_json_schema(&mut schema);
        let root = &schema["properties"]["root"];
        assert_eq!(root["type"], "object");
        assert_eq!(root["properties"]["value"]["type"], "string");
        let next = &root["properties"]["next"];
        assert_eq!(next["type"], "object");
        assert!(next["description"]
            .as_str()
            .unwrap_or("")
            .contains("Cyclic $ref"));
    }

    #[test]
    fn test_issue_3682_array_with_properties_preserves_items_and_strips_properties() {
        // [FIX #3682] 当节点同时携带 type: array 和 properties 时，
        // Gemini Protobuf 约束：ARRAY 禁止包含 properties，且必须包含 items。
        // 必须剥离 properties 并保留/补全 items，严禁误将 items 移除。
        let mut schema = json!({
            "type": "array",
            "properties": {
                "ignored_key": { "type": "string" }
            },
            "items": { "type": "number" }
        });

        clean_json_schema(&mut schema);

        assert_eq!(schema["type"], "array");
        assert!(
            schema.get("properties").is_none(),
            "properties must be stripped from array schema"
        );
        assert_eq!(schema["items"]["type"], "number");
    }

    #[test]
    fn test_union_array_type_gets_items_fallback() {
        // 验证带有联合类型的数组 (type: ["array", "null"]) 即使未显式声明 items，
        // 也能在解包为 type: "array" 后正确兜底注入 items: { type: "string" }
        let mut schema = json!({
            "type": ["array", "null"]
        });

        clean_json_schema(&mut schema);

        assert_eq!(schema["type"], "array");
        assert_eq!(schema["items"], json!({ "type": "string" }));
        assert!(schema["description"]
            .as_str()
            .unwrap_or("")
            .contains("(nullable)"));
    }

    #[test]
    fn test_issue_4001_nested_array_items_missing_type_array_injected() {
        // [FIX #4001] 嵌套数组/二维数组场景：
        // commandArguments 本身为 array，其 items 又包含 items（即 elements 为 array），
        // 但中间层 items 节点遗漏了 type: "array" 声明，导致 Gemini 上游报：
        // * GenerateContentRequest.tools[N]...properties[commandArguments].items.items: field predicate failed: $type == Type.ARRAY
        let mut schema = json!({
            "type": "object",
            "properties": {
                "commandArguments": {
                    "type": "array",
                    "items": {
                        "items": {
                            "type": "string"
                        }
                    }
                }
            }
        });

        clean_json_schema(&mut schema);

        // 验证中间层 items 节点被精准且稳固地补全了 type: "array"
        let items_node = &schema["properties"]["commandArguments"]["items"];
        assert_eq!(
            items_node["type"], "array",
            "Intermediate items schema node must have type: 'array' when containing nested items"
        );
        assert_eq!(
            items_node["items"]["type"], "string",
            "Inner items type should be preserved"
        );
    }

    #[test]
    fn test_sanitize_function_declaration_root_drops_unknown_fields() {
        let mut decl = json!({
            "name": "view_file",
            "description": "Read a file",
            "parameters": { "type": "object", "properties": { "tools": { "type": "string" } } },
            "response": { "type": "object" },
            "tools": [{ "name": "nested" }],
            "strict": true,
            "type": "function"
        });

        assert!(sanitize_function_declaration_root(&mut decl));

        let obj = decl.as_object().expect("declaration stays an object");
        assert!(obj.contains_key("name"));
        assert!(obj.contains_key("description"));
        assert!(obj.contains_key("parameters"));
        assert!(obj.contains_key("response"));
        assert!(
            !obj.contains_key("tools"),
            "unknown root field must be dropped"
        );
        assert!(!obj.contains_key("strict"));
        assert!(!obj.contains_key("type"));
        // Nested schema properties are untouched (only the root key is filtered).
        assert_eq!(
            decl["parameters"]["properties"]["tools"]["type"], "string",
            "property named tools inside parameters must stay intact"
        );

        // No-op on already-clean objects and non-object values.
        let mut clean = json!({ "name": "f", "description": "d" });
        assert!(!sanitize_function_declaration_root(&mut clean));
        assert!(!clean.get("name").is_none());
        let mut scalar = json!("not-an-object");
        assert!(!sanitize_function_declaration_root(&mut scalar));
        assert_eq!(scalar, json!("not-an-object"));
    }
}
