// HTTP 会话历史存储
// 为 /v1/responses POST 提供 previous_response_id 链式历史支持
// 这样即使客户端用 HTTP 而不是 WebSocket，也能实现多轮对话

use crate::proxy::handlers::openai::get_cached_tool_call;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const SESSION_TTL_SECS: u64 = 3600; // 1小时过期
const MAX_HTTP_SESSIONS: usize = 2048; // 长跑服务端硬容量上限，防止高并发下内存无界增长
const MAX_PARENT_CHAIN_DEPTH: usize = 128; // 父链最大深度，超限时拍平防止历史 Arc 链无限滞留内存

#[derive(Debug, Clone)]
pub struct HttpSessionEntry {
    /// 对话历史：instructions + 所有 input items（包括历史response输出）
    pub input_items: Vec<Value>,
    /// 系统指令
    pub instructions: String,
    /// 模型名
    pub model: String,
    /// 上次访问时间（用于TTL淘汰）
    pub last_accessed: Instant,
}

#[derive(Debug)]
struct SessionNode {
    parent: Option<Arc<SessionNode>>,
    depth: usize,
    input_delta: Vec<Value>,
    response_output: Vec<Value>,
    instructions: String,
    model: String,
    routing_session_id: String,
}

#[derive(Debug, Clone)]
pub struct SessionParent(Arc<SessionNode>);

impl SessionParent {
    pub fn routing_session_id(&self) -> &str {
        &self.0.routing_session_id
    }
}

struct StoredSession {
    node: Arc<SessionNode>,
    last_accessed: Instant,
}

struct HttpSessionStore {
    sessions: HashMap<String, StoredSession>,
}

impl HttpSessionStore {
    fn new() -> Self {
        Self {
            sessions: HashMap::new(),
        }
    }

    /// 仅在持锁期间刷新访问时间并浅克隆 `Arc<SessionNode>`，
    /// 将 O(N) 历史深拷贝 `materialize_history` 彻底移出全局互斥锁。
    fn get_node(&mut self, response_id: &str) -> Option<(Arc<SessionNode>, Instant)> {
        let stored = self.sessions.get_mut(response_id)?;
        stored.last_accessed = Instant::now();
        Some((stored.node.clone(), stored.last_accessed))
    }

    #[cfg(test)]
    fn get(&mut self, response_id: &str) -> Option<(HttpSessionEntry, SessionParent)> {
        let (node, last_accessed) = self.get_node(response_id)?;
        Some(build_entry_from_node(node, last_accessed))
    }

    fn insert(&mut self, response_id: String, entry: HttpSessionEntry) {
        self.insert_delta(
            response_id,
            None,
            entry.input_items,
            Vec::new(),
            entry.instructions,
            entry.model,
            None,
        );
    }

    fn insert_delta(
        &mut self,
        response_id: String,
        parent: Option<SessionParent>,
        input_delta: Vec<Value>,
        response_output: Vec<Value>,
        instructions: String,
        model: String,
        routing_session_id: Option<String>,
    ) {
        let routing_session_id = routing_session_id.unwrap_or_else(|| response_id.clone());
        let parent_arc = parent.map(|p| p.0);
        let (node_parent, node_depth, node_input_delta) = match parent_arc {
            Some(ref p) if p.depth + 1 >= MAX_PARENT_CHAIN_DEPTH => {
                // 超出父链深度阈值时拍平为新的根节点，释放更早期节点上的 Arc 强引用链
                let mut flattened = materialize_history(p);
                flattened.extend(input_delta);
                (None, 0, flattened)
            }
            Some(p) => {
                let d = p.depth + 1;
                (Some(p), d, input_delta)
            }
            None => (None, 0, input_delta),
        };
        self.sessions.insert(
            response_id,
            StoredSession {
                node: Arc::new(SessionNode {
                    parent: node_parent,
                    depth: node_depth,
                    input_delta: node_input_delta,
                    response_output,
                    instructions,
                    model,
                    routing_session_id,
                }),
                last_accessed: Instant::now(),
            },
        );
        self.evict_expired_and_enforce_cap(MAX_HTTP_SESSIONS);
    }

    fn evict_expired_and_enforce_cap(&mut self, max_entries: usize) {
        let ttl = Duration::from_secs(SESSION_TTL_SECS);
        if self.sessions.len() > max_entries || self.sessions.len() % 64 == 0 {
            self.sessions
                .retain(|_, stored| stored.last_accessed.elapsed() < ttl);
        }
        if self.sessions.len() > max_entries {
            let target = (max_entries * 4 / 5).max(1);
            let to_remove = self.sessions.len().saturating_sub(target);
            let mut entries: Vec<(String, Instant)> = self
                .sessions
                .iter()
                .map(|(k, v)| (k.clone(), v.last_accessed))
                .collect();
            entries.sort_by_key(|(_, ts)| *ts);
            for (k, _) in entries.into_iter().take(to_remove) {
                self.sessions.remove(&k);
            }
        }
    }
}

fn build_entry_from_node(
    node: Arc<SessionNode>,
    last_accessed: Instant,
) -> (HttpSessionEntry, SessionParent) {
    (
        HttpSessionEntry {
            input_items: materialize_history(&node),
            instructions: node.instructions.clone(),
            model: node.model.clone(),
            last_accessed,
        },
        SessionParent(node),
    )
}

fn materialize_history(node: &Arc<SessionNode>) -> Vec<Value> {
    let mut chain = Vec::new();
    let mut current = Some(node.clone());
    while let Some(node) = current {
        chain.push(node.clone());
        current = node.parent.clone();
    }

    let capacity = chain
        .iter()
        .map(|node| node.input_delta.len() + node.response_output.len())
        .sum();
    let mut history = Vec::with_capacity(capacity);
    for node in chain.into_iter().rev() {
        history.extend(node.input_delta.iter().cloned());
        history.extend(node.response_output.iter().cloned());
    }
    history
}

static STORE: OnceLock<Mutex<HttpSessionStore>> = OnceLock::new();

fn store() -> &'static Mutex<HttpSessionStore> {
    STORE.get_or_init(|| Mutex::new(HttpSessionStore::new()))
}

/// 根据 previous_response_id 查找历史会话（锁内仅浅克隆 Arc，锁外展开历史）
pub async fn get_session(previous_response_id: &str) -> Option<HttpSessionEntry> {
    let (node, last_accessed) = {
        let mut guard = store().lock().await;
        guard.get_node(previous_response_id)?
    };
    Some(build_entry_from_node(node, last_accessed).0)
}

pub async fn get_session_with_parent(
    previous_response_id: &str,
) -> Option<(HttpSessionEntry, SessionParent)> {
    let (node, last_accessed) = {
        let mut guard = store().lock().await;
        guard.get_node(previous_response_id)?
    };
    Some(build_entry_from_node(node, last_accessed))
}

/// 保存新的会话状态（以 response_id 为 key）
pub async fn save_session(response_id: String, entry: HttpSessionEntry) {
    store().lock().await.insert(response_id, entry);
}

/// 保存 Responses 本轮增量；父节点的 Arc 强引用保证分支共享祖先。
pub async fn save_session_delta(
    response_id: String,
    parent: Option<SessionParent>,
    input_delta: Vec<Value>,
    response_output: Vec<Value>,
    instructions: String,
    model: String,
    routing_session_id: String,
) {
    store().lock().await.insert_delta(
        response_id,
        parent,
        input_delta,
        response_output,
        instructions,
        model,
        Some(routing_session_id),
    );
}

pub struct PreparedSessionInput {
    pub merged: Vec<Value>,
    pub delta: Vec<Value>,
    pub reset_parent: bool,
}

/// 合并请求历史，并在客户端回放完整历史时仅提取新增项。
pub fn prepare_session_input(
    history: Vec<Value>,
    new_input: Vec<Value>,
    tool_call_cache: &HashMap<String, Value>,
) -> PreparedSessionInput {
    prepare_session_input_with_storage(history, new_input, tool_call_cache, true)
}

/// Restore the complete model input while optionally retaining a delta for storage.
pub fn prepare_session_input_with_storage(
    history: Vec<Value>,
    new_input: Vec<Value>,
    tool_call_cache: &HashMap<String, Value>,
    retain_delta: bool,
) -> PreparedSessionInput {
    let reset_parent = new_input.iter().any(|item| {
        matches!(
            item.get("type").and_then(Value::as_str),
            Some("compaction") | Some("compaction_summary")
        )
    });
    let exact_replay = !history.is_empty() && new_input.starts_with(&history);
    let replayed_through = if reset_parent || exact_replay {
        None
    } else {
        let history_ids: std::collections::HashSet<&str> = history
            .iter()
            .filter_map(|item| item.get("id").and_then(Value::as_str))
            .filter(|id| !id.is_empty())
            .collect();
        new_input.iter().rposition(|item| {
            item.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| history_ids.contains(id))
        })
    };

    // Helper: check if two input items are semantically equivalent (ignoring volatile fields like id)
    let items_semantically_equal = |a: &Value, b: &Value| -> bool {
        let role_a = a.get("role").and_then(Value::as_str);
        let role_b = b.get("role").and_then(Value::as_str);
        let type_a = a.get("type").and_then(Value::as_str);
        let type_b = b.get("type").and_then(Value::as_str);
        let content_a = a.get("content").or_else(|| a.get("text"));
        let content_b = b.get("content").or_else(|| b.get("text"));
        role_a == role_b && type_a == type_b && content_a == content_b
    };

    // Semantic prefix match: check if new_input starts with history semantically
    let semantic_prefix_match = !history.is_empty()
        && new_input.len() >= history.len()
        && history
            .iter()
            .zip(new_input.iter())
            .all(|(h, n)| items_semantically_equal(h, n));

    // Semantic suffix find: find last item of history in new_input
    let semantic_suffix_idx = if !history.is_empty()
        && !reset_parent
        && !exact_replay
        && replayed_through.is_none()
        && !semantic_prefix_match
    {
        let last_h = &history[history.len() - 1];
        new_input
            .iter()
            .rposition(|n| items_semantically_equal(last_h, n))
    } else {
        None
    };

    let (delta_source, use_new_input_as_merged) = if reset_parent || history.is_empty() {
        (new_input.clone(), false)
    } else if exact_replay {
        (new_input[history.len()..].to_vec(), false)
    } else if semantic_prefix_match {
        (new_input[history.len()..].to_vec(), false)
    } else if let Some(index) = replayed_through {
        (new_input[index + 1..].to_vec(), false)
    } else if let Some(index) = semantic_suffix_idx {
        (new_input[index + 1..].to_vec(), false)
    } else if new_input.len() >= history.len() {
        // [FIX #3382] Fallback protection:
        // When the client sends full conversation history but formatting/IDs differed
        // such that no boundary was identified, appending all of new_input to history
        // would double the history (2x, 4x, ...). Instead, treat new_input as the authoritative
        // current history, extracting the last element as delta.
        tracing::warn!(
            "[Session] Match failed but new_input (len: {}) >= history (len: {}). Preventing history duplication.",
            new_input.len(),
            history.len()
        );
        let delta_slice = if new_input.is_empty() {
            Vec::new()
        } else {
            vec![new_input.last().unwrap().clone()]
        };
        (delta_slice, true)
    } else {
        (new_input.clone(), false)
    };

    let delta = merge_history_with_new_input(Vec::new(), &[], delta_source, tool_call_cache);
    let stored_delta = if retain_delta {
        delta.clone()
    } else {
        Vec::new()
    };
    let merged = if reset_parent || history.is_empty() {
        delta
    } else if use_new_input_as_merged {
        merge_history_with_new_input(Vec::new(), &[], new_input, tool_call_cache)
    } else {
        merge_history_with_new_input(history, &[], delta, tool_call_cache)
    };

    PreparedSessionInput {
        merged,
        delta: stored_delta,
        reset_parent,
    }
}

/// 把上一轮的 response output items 转成 input items 追加到历史中
/// 同时把新的 user input items 追加进去
/// 返回合并后的 input items
pub fn merge_history_with_new_input(
    mut history: Vec<Value>,
    response_output: &[Value],
    new_input: Vec<Value>,
    tool_call_cache: &HashMap<String, Value>,
) -> Vec<Value> {
    // 检测新输入中是否包含 compaction / compaction_summary，如果包含，说明客户端正在发送压缩后的全新完整历史
    let has_compaction = new_input.iter().any(|item| {
        let t = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        t == "compaction" || t == "compaction_summary"
    });

    if has_compaction {
        tracing::info!(
            "[Session] Compaction detected in new input. Overwriting stale history (new items: {})",
            new_input.len()
        );
        // 过滤掉 compaction 本身
        let mut filtered = Vec::new();
        for item in new_input {
            let t = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if t == "compaction" || t == "compaction_summary" {
                continue;
            }
            filtered.push(item);
        }
        repair_tool_calls(&mut filtered, tool_call_cache);
        return dedupe_input_items(filtered);
    }

    // 追加上一轮 response output（assistant消息、工具调用等）
    for item in response_output {
        history.push(item.clone());
    }

    // 追加新的 input items
    for item in new_input {
        let t = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if t == "compaction" || t == "compaction_summary" {
            continue;
        }
        history.push(item);
    }

    // 修复工具调用（确保function_call_output前有对应的function_call）
    repair_tool_calls(&mut history, tool_call_cache);

    // 去重
    dedupe_input_items(history)
}

fn repair_tool_calls(items: &mut Vec<Value>, tool_call_cache: &HashMap<String, Value>) {
    let mut call_present = std::collections::HashSet::new();
    for item in items.iter() {
        let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if item_type == "function_call" || item_type == "custom_tool_call" {
            if let Some(call_id) = item.get("call_id").and_then(|v| v.as_str()) {
                call_present.insert(call_id.to_string());
            }
        }
    }

    let mut new_items = Vec::new();
    let mut inserted = std::collections::HashSet::new();
    for item in items.drain(..) {
        let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if item_type == "function_call_output" || item_type == "custom_tool_call_output" {
            if let Some(call_id) = item.get("call_id").and_then(|v| v.as_str()) {
                if !call_id.is_empty()
                    && !call_present.contains(call_id)
                    && !inserted.contains(call_id)
                {
                    if let Some(cached_call) = tool_call_cache
                        .get(call_id)
                        .cloned()
                        .or_else(|| get_cached_tool_call(call_id))
                    {
                        new_items.push(cached_call.clone());
                        inserted.insert(call_id.to_string());
                    }
                }
            }
        }
        new_items.push(item);
    }
    *items = new_items;
}

fn dedupe_input_items(items: Vec<Value>) -> Vec<Value> {
    use std::collections::{HashMap, HashSet};
    let mut referenced_call_ids = HashSet::new();
    for item in &items {
        let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if item_type == "function_call_output" || item_type == "custom_tool_call_output" {
            if let Some(call_id) = item.get("call_id").and_then(|v| v.as_str()) {
                if !call_id.is_empty() {
                    referenced_call_ids.insert(call_id.to_string());
                }
            }
        }
    }

    let mut keep_map: HashMap<String, usize> = HashMap::new();
    for (idx, item) in items.iter().enumerate() {
        let item_id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if item_id.is_empty() {
            continue;
        }
        let call_id = item.get("call_id").and_then(|v| v.as_str()).unwrap_or("");
        let is_referenced = !call_id.is_empty() && referenced_call_ids.contains(call_id);
        if let Some(&existing_idx) = keep_map.get(item_id) {
            let existing_call_id = items[existing_idx]
                .get("call_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let existing_referenced =
                !existing_call_id.is_empty() && referenced_call_ids.contains(existing_call_id);
            if is_referenced || !existing_referenced {
                keep_map.insert(item_id.to_string(), idx);
            }
        } else {
            keep_map.insert(item_id.to_string(), idx);
        }
    }

    let mut keep_indices = std::collections::HashSet::new();
    for (_, idx) in keep_map {
        keep_indices.insert(idx);
    }

    let mut filtered = Vec::new();
    for (idx, item) in items.into_iter().enumerate() {
        let item_id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if !item_id.is_empty() && !keep_indices.contains(&idx) {
            continue;
        }
        filtered.push(item);
    }
    filtered
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(text: &str) -> HttpSessionEntry {
        HttpSessionEntry {
            input_items: vec![json!({
                "id": format!("msg-{text}"),
                "type": "message",
                "role": "user",
                "content": text
            })],
            instructions: "be concise".to_string(),
            model: "gemini-3.7-flash-high".to_string(),
            last_accessed: Instant::now(),
        }
    }

    #[test]
    fn responses_store_false_restores_full_input_without_retaining_delta() {
        let history = vec![
            json!({"id": "old", "role": "user", "content": "x".repeat(32768)}),
            json!({"id": "answer", "role": "assistant", "content": "prior answer"}),
        ];
        let next = json!({"id": "new", "role": "user", "content": "y".repeat(32768)});
        let mut full_input = history.clone();
        full_input.push(next.clone());
        for replay in [vec![next], full_input.clone()] {
            let prepared =
                prepare_session_input_with_storage(history.clone(), replay, &HashMap::new(), false);
            assert!(prepared.delta.is_empty());
            assert_eq!(prepared.merged, full_input);
        }
        let prepared =
            prepare_session_input_with_storage(Vec::new(), history.clone(), &HashMap::new(), false);
        assert!(prepared.delta.is_empty());
        assert_eq!(prepared.merged, history);
    }

    #[test]
    fn responses_store_false_full_tool_replay_needs_no_global_cache() {
        let call_id = format!("uncached-{}", uuid::Uuid::new_v4());
        let input = vec![
            json!({"id":"call-item", "type":"function_call", "call_id":call_id, "name":"shell_command", "arguments":"{\"command\":\"pwd\"}"}),
            json!({"type":"function_call_output", "call_id":call_id, "output":"/synthetic/workspace"}),
            json!({"role":"user", "content":"continue"}),
        ];
        assert!(get_cached_tool_call(&call_id).is_none());
        let prepared =
            prepare_session_input_with_storage(Vec::new(), input.clone(), &HashMap::new(), false);
        assert!(prepared.delta.is_empty());
        assert_eq!(prepared.merged, input);
    }

    #[test]
    fn session_chain_stores_delta_and_materializes_history() {
        let mut store = HttpSessionStore::new();
        store.insert("resp-1".to_string(), entry("first"));
        let (root, parent) = store.get("resp-1").expect("root");
        let mut replay = root.input_items.clone();
        replay.push(json!({"id": "msg-second", "content": "second"}));
        let prepared = prepare_session_input(root.input_items, replay, &HashMap::new());
        assert_eq!(prepared.delta.len(), 1);
        assert_eq!(prepared.merged.len(), 2);
        store.insert_delta(
            "resp-2".to_string(),
            Some(parent),
            prepared.delta,
            vec![json!({"id": "out-second", "content": "answer"})],
            "be concise".to_string(),
            "gemini-3.7-flash-high".to_string(),
            Some("routing-root".to_string()),
        );

        let (previous, _) = store.get("resp-2").expect("child");
        assert_eq!(previous.input_items[0]["content"], "first");
        assert_eq!(previous.input_items.len(), 3);
        assert_eq!(store.sessions["resp-2"].node.input_delta.len(), 1);
        assert_eq!(store.sessions["resp-2"].node.response_output.len(), 1);
    }

    #[test]
    fn old_response_id_branches_share_parent() {
        let mut store = HttpSessionStore::new();
        store.insert("resp-root".to_string(), entry("root"));
        let (_, parent_a) = store.get("resp-root").expect("parent a");
        let (_, parent_b) = store.get("resp-root").expect("parent b");
        assert!(Arc::ptr_eq(&parent_a.0, &parent_b.0));

        store.insert_delta(
            "resp-a".to_string(),
            Some(parent_a),
            vec![json!({"content": "branch a"})],
            Vec::new(),
            String::new(),
            String::new(),
            Some("routing-root".to_string()),
        );
        store.insert_delta(
            "resp-b".to_string(),
            Some(parent_b),
            vec![json!({"content": "branch b"})],
            Vec::new(),
            String::new(),
            String::new(),
            Some("routing-root".to_string()),
        );

        let parent_a = store.sessions["resp-a"].node.parent.as_ref().unwrap();
        let parent_b = store.sessions["resp-b"].node.parent.as_ref().unwrap();
        assert!(Arc::ptr_eq(parent_a, parent_b));
        assert_eq!(
            store.sessions["resp-a"].node.routing_session_id,
            "routing-root"
        );
        assert_eq!(
            store.sessions["resp-b"].node.routing_session_id,
            "routing-root"
        );
    }

    #[test]
    fn prepare_session_input_prevents_duplication_on_full_history_replay_without_ids() {
        // Test case when client resends full history without IDs:
        // history has 2 messages, new_input has 3 messages (the same 2 + 1 new), but no "id" field.
        let history = vec![
            json!({"role": "user", "type": "message", "content": "hello"}),
            json!({"role": "assistant", "type": "message", "content": "hi there"}),
        ];
        let new_input = vec![
            json!({"role": "user", "type": "message", "content": "hello"}),
            json!({"role": "assistant", "type": "message", "content": "hi there"}),
            json!({"role": "user", "type": "message", "content": "next question"}),
        ];

        let prepared = prepare_session_input(history, new_input, &HashMap::new());
        // Delta should be the 1 new message, not all 3 messages!
        assert_eq!(prepared.delta.len(), 1);
        assert_eq!(prepared.delta[0]["content"], "next question");
        // Merged history should be 3 messages, NOT 5 (2 + 3)!
        assert_eq!(prepared.merged.len(), 3);
    }

    #[test]
    fn prepare_session_input_fallback_avoids_duplication_when_unmatched() {
        let history = vec![
            json!({"role": "user", "type": "message", "content": "msg 1"}),
            json!({"role": "assistant", "type": "message", "content": "msg 2"}),
        ];
        // Client sends 2 different messages (length >= history)
        let new_input = vec![
            json!({"role": "user", "type": "message", "content": "different 1"}),
            json!({"role": "assistant", "type": "message", "content": "different 2"}),
        ];

        let prepared = prepare_session_input(history, new_input, &HashMap::new());
        // Should not duplicate to 4 items
        assert_eq!(prepared.merged.len(), 2);
    }

    #[test]
    fn http_session_store_enforces_hard_cap_and_flattens_deep_parent_chains() {
        let mut store = HttpSessionStore::new();
        for i in 0..25 {
            store.insert_delta(
                format!("resp-{i}"),
                None,
                vec![json!({"role": "user", "content": format!("m-{i}")})],
                vec![],
                "sys".to_string(),
                "m".to_string(),
                None,
            );
            store.evict_expired_and_enforce_cap(10);
        }
        assert!(store.sessions.len() <= 10);

        // Deep chain flattening preserves full history while bounding parent depth
        let mut parent = None;
        for step in 0..(MAX_PARENT_CHAIN_DEPTH + 5) {
            let id = format!("chain-{step}");
            store.insert_delta(
                id.clone(),
                parent,
                vec![json!({"role": "user", "content": format!("u-{step}")})],
                vec![],
                "sys".to_string(),
                "m".to_string(),
                Some("route-1".to_string()),
            );
            let (entry, next_parent) = store.get(&id).expect("chain entry");
            assert_eq!(entry.input_items.len(), step + 1);
            assert!(next_parent.0.depth < MAX_PARENT_CHAIN_DEPTH);
            parent = Some(next_parent);
        }
    }
}
