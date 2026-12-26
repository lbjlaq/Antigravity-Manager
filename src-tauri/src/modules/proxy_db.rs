use crate::proxy::config::LogRetentionConfig;
use crate::proxy::monitor::ProxyRequestLog;
use dashmap::DashMap;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use rusqlite::{params, Connection, OpenFlags};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

struct ToolSignatureWriteDb {
    path: PathBuf,
    conn: Connection,
    writes_since_prune: usize,
    last_prune_ms: i64,
}

struct ProxyLogWriteDb {
    path: PathBuf,
    conn: Connection,
    writes_since_shrink: usize,
}

const PROXY_LOG_SHRINK_WRITE_INTERVAL: usize = 256;

static LOG_WRITE_LOCK: Mutex<()> = Mutex::new(());
static PROXY_LOG_WRITE_DB: OnceLock<Mutex<Option<ProxyLogWriteDb>>> = OnceLock::new();
struct ToolSigReadPool {
    path: PathBuf,
    conns: Vec<Arc<Mutex<Connection>>>,
    next: AtomicUsize,
}

static TOOL_SIGNATURE_DB: OnceLock<Mutex<Option<Arc<ToolSigReadPool>>>> = OnceLock::new();
static TOOL_SIGNATURE_WRITE_DB: OnceLock<Mutex<Option<ToolSignatureWriteDb>>> = OnceLock::new();
static TOOL_SIG_GLOBAL_EPOCH: AtomicU64 = AtomicU64::new(1);
static TOOL_SIG_KEY_EPOCH_SEQ: AtomicU64 = AtomicU64::new(1);
static TOOL_SIG_KEY_EPOCHS: OnceLock<DashMap<String, u64>> = OnceLock::new();

const TOOL_SIG_PRUNE_WRITE_INTERVAL: usize = 128;
const TOOL_SIG_PRUNE_TIME_INTERVAL_MS: i64 = 5 * 60 * 1000;

const THOUGHT_RAW_MAGIC: &[u8] = b"RAW1";
const THOUGHT_GZIP_MAGIC: &[u8] = b"AGZ1";
const MIN_GZIP_THOUGHT: usize = 384;
pub const SENTINEL_SIGNATURE: &str = "c2tpcF90aG91Z2h0X3NpZ25hdHVyZV92YWxpZGF0b3I=";
pub const LEGACY_SENTINEL_SIGNATURE: &str = "skip_thought_signature_validator";
pub const MIN_REAL_SIGNATURE: usize = 32;

#[inline]
pub fn is_sentinel_signature(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed == SENTINEL_SIGNATURE || trimmed == LEGACY_SENTINEL_SIGNATURE
}

pub fn normalize_and_heal_signature(sig: &str) -> Option<String> {
    if sig.is_empty() || is_sentinel_signature(sig) {
        return None;
    }
    // 自愈防裂化：若签名被误传或脏存储为原始 Protobuf 二进制 (首字节 0x12)，自动纠正编码为标准 Base64
    let normalized = if sig.as_bytes().first() == Some(&0x12) {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(sig.as_bytes())
    } else {
        sig.to_string()
    };
    if normalized.len() >= MIN_REAL_SIGNATURE {
        Some(normalized)
    } else {
        None
    }
}

fn persist_signature(signature: Option<&str>) -> Option<String> {
    signature.and_then(normalize_and_heal_signature)
}

/// Tool turns match by tool_id at fill time — visible/tool_names are in the request JSON.
/// Only text-only turns keep visible so prefix matching still works after restart.
fn persist_visible<'a>(tool_ids: &[String], visible: &'a str) -> &'a str {
    if tool_ids.is_empty() {
        visible
    } else {
        ""
    }
}

fn pack_thought(s: &str) -> Vec<u8> {
    if s.len() >= MIN_GZIP_THOUGHT {
        let mut enc = GzEncoder::new(Vec::with_capacity(s.len() / 2), Compression::fast());
        if enc.write_all(s.as_bytes()).is_ok() {
            if let Ok(buf) = enc.finish() {
                if buf.len() + THOUGHT_GZIP_MAGIC.len() < s.len() {
                    let mut out = Vec::with_capacity(THOUGHT_GZIP_MAGIC.len() + buf.len());
                    out.extend_from_slice(THOUGHT_GZIP_MAGIC);
                    out.extend_from_slice(&buf);
                    return out;
                }
            }
        }
    }
    let mut out = Vec::with_capacity(THOUGHT_RAW_MAGIC.len() + s.len());
    out.extend_from_slice(THOUGHT_RAW_MAGIC);
    out.extend_from_slice(s.as_bytes());
    out
}

fn unpack_thought(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(THOUGHT_GZIP_MAGIC) {
        let mut decoder = GzDecoder::new(rest);
        let mut s = String::new();
        if decoder.read_to_string(&mut s).is_ok() {
            return s;
        }
    }
    if let Some(rest) = bytes.strip_prefix(THOUGHT_RAW_MAGIC) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn get_proxy_db_path() -> Result<PathBuf, String> {
    let data_dir = crate::modules::account::get_data_dir()?;
    Ok(data_dir.join("proxy_logs.db"))
}

pub fn get_thinking_db_path() -> Result<PathBuf, String> {
    let data_dir = crate::modules::account::get_data_dir()?;
    Ok(data_dir.join("thinking_store.db"))
}

fn apply_fast_pragmas(conn: &Connection) -> Result<(), String> {
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(|e| e.to_string())?;
    conn.pragma_update(None, "busy_timeout", 5000)
        .map_err(|e| e.to_string())?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(|e| e.to_string())?;
    let _ = conn.pragma_update(None, "cache_size", -64000);
    let _ = conn.pragma_update(None, "temp_store", "MEMORY");
    let _ = conn.pragma_update(None, "mmap_size", 268435456);
    Ok(())
}

fn apply_log_pragmas(conn: &Connection) -> Result<(), String> {
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(|e| e.to_string())?;
    conn.pragma_update(None, "busy_timeout", 5000)
        .map_err(|e| e.to_string())?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(|e| e.to_string())?;
    // Keep proxy_logs.db page cache modest (8 MB) to avoid glibc C-heap bloat (Issue #4054).
    let _ = conn.pragma_update(None, "cache_size", -8000);
    let _ = conn.pragma_update(None, "temp_store", "MEMORY");
    let _ = conn.pragma_update(None, "mmap_size", 67108864);
    Ok(())
}

fn connect_db() -> Result<Connection, String> {
    let db_path = get_proxy_db_path()?;
    let conn = Connection::open(db_path).map_err(|e| e.to_string())?;
    apply_log_pragmas(&conn)?;
    Ok(conn)
}

/// Lightweight read-only SQLite liveness probe for deep health checks.
/// Avoids creating/modifying the DB file or applying heavy write pragmas, while
/// reading `sqlite_master` so SQLite actually opens page 1, acquires a shared
/// read lock, and enforces `busy_timeout`.
pub fn ping() -> Result<(), String> {
    let db_path = get_proxy_db_path()?;
    ping_path(&db_path)
}

fn ping_path(db_path: &std::path::Path) -> Result<(), String> {
    use rusqlite::OptionalExtension;

    if !db_path.exists() {
        let dir_ok = db_path.parent().map(|p| p.is_dir()).unwrap_or(false);
        return if dir_ok {
            Ok(())
        } else {
            Err("proxy_db data directory missing".to_string())
        };
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;
    conn.pragma_update(None, "busy_timeout", 500)
        .map_err(|e| e.to_string())?;
    conn.query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(()))
        .optional()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn reset_proxy_log_write_db() {
    if let Some(slot) = PROXY_LOG_WRITE_DB.get() {
        if let Ok(mut guard) = slot.lock() {
            *guard = None;
        }
    }
}

pub fn is_synthetic_tool_id(id: &str) -> bool {
    id.starts_with("call_") && id.chars().filter(|&c| c == '_').count() >= 3
}

fn init_thinking_schema(conn: &Connection) -> Result<(), String> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS thinking_records (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_key TEXT NOT NULL,
            fingerprint TEXT NOT NULL,
            thought TEXT NOT NULL,
            signature TEXT,
            tool_ids TEXT NOT NULL,
            tool_names TEXT NOT NULL,
            visible TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            last_accessed INTEGER
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // 动态升级：增加 primary_tool_id 列用于旧版兼容点查
    let _ = conn.execute(
        "ALTER TABLE thinking_records ADD COLUMN primary_tool_id TEXT",
        [],
    );

    // 动态升级：增加 causal_tool_id 列用于确定性因果伪哈希 ID 极速穿透点查
    let _ = conn.execute(
        "ALTER TABLE thinking_records ADD COLUMN causal_tool_id TEXT",
        [],
    );

    // 动态升级：增加 context_anchor 列用于区分相同纯文本回复的不同前置因果轮次
    let _ = conn.execute(
        "ALTER TABLE thinking_records ADD COLUMN context_anchor TEXT",
        [],
    );

    // 1. 覆盖 load_thinking_records 的正向序列扫描 (ORDER BY id ASC)，同时完美承接逆序扫描 (ORDER BY id DESC)
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_thinking_rec_seq ON thinking_records (session_key, id ASC)",
        [],
    );
    // 2. 覆盖基于 causal_tool_id 的快速穿透点查 (极简 Partial Index，极致纳秒响应)
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_thinking_rec_causal ON thinking_records (session_key, causal_tool_id) WHERE causal_tool_id IS NOT NULL",
        [],
    );
    // 3. 覆盖基于 primary_tool_id 的快速穿透点查 (兼容旧版数据)
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_thinking_rec_tool ON thinking_records (session_key, primary_tool_id) WHERE primary_tool_id IS NOT NULL",
        [],
    );
    // 4. 覆盖基于 fingerprint 的指纹点查
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_thinking_rec_fp ON thinking_records (session_key, fingerprint)",
        [],
    );
    // 5. 覆盖历史清理时间索引
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_thinking_rec_accessed ON thinking_records (last_accessed ASC)",
        [],
    );
    // 6. 覆盖基于 signature 的精准穿透点查 (极简 Partial Index，WHERE signature IS NOT NULL)
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_thinking_rec_sig ON thinking_records (session_key, signature) WHERE signature IS NOT NULL",
        [],
    );

    // 7. 索引大瘦身：安全清理物理冗余的重复索引，削减写放大开销
    let _ = conn.execute("DROP INDEX IF EXISTS idx_thinking_rec_latest", []);
    let _ = conn.execute("DROP INDEX IF EXISTS idx_thinking_rec_session", []);
    conn.execute(
        "CREATE TABLE IF NOT EXISTS thinking_sessions (
            session_key TEXT PRIMARY KEY,
            last_accessed INTEGER NOT NULL
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS thinking_meta (
            k TEXT PRIMARY KEY,
            v TEXT NOT NULL
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn open_thinking_db_at(db_path: &PathBuf) -> Result<Connection, String> {
    let conn = Connection::open(db_path).map_err(|e| e.to_string())?;
    apply_fast_pragmas(&conn)?;
    init_thinking_schema(&conn)?;
    Ok(conn)
}

static THINKING_DB: OnceLock<Mutex<Option<(PathBuf, Connection)>>> = OnceLock::new();

struct ThinkingReadPool {
    path: PathBuf,
    conns: Vec<Arc<Mutex<Connection>>>,
    next: AtomicUsize,
}

static THINKING_READ_POOL: OnceLock<Mutex<Option<Arc<ThinkingReadPool>>>> = OnceLock::new();

enum ThinkingWriteCmd {
    SaveRecord {
        epoch: u64,
        db_path: PathBuf,
        session_key: String,
        fingerprint: String,
        thought: String,
        signature: Option<String>,
        tool_ids: Vec<String>,
        tool_names: Vec<String>,
        visible: String,
        context_anchor: Option<String>,
    },
    TouchSession {
        epoch: u64,
        db_path: PathBuf,
        session_key: String,
    },
    HealCausalId {
        epoch: u64,
        db_path: PathBuf,
        rec_id: i64,
        causal_id: String,
    },
    HealSignature {
        epoch: u64,
        db_path: PathBuf,
        rec_id: i64,
        signature: String,
    },
    Flush(std::sync::mpsc::SyncSender<()>),
}

static THINKING_WRITE_TX: OnceLock<std::sync::mpsc::SyncSender<ThinkingWriteCmd>> = OnceLock::new();
static PENDING_THINKING_WRITES: AtomicUsize = AtomicUsize::new(0);
/// Monotonic clear epoch: bumped by `clear_all_thinking_data()` so any in-flight
/// `enqueue_*` command captured before a clear is skipped instead of resurrecting deleted rows.
static THINKING_CLEAR_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn thinking_writer_tx() -> &'static std::sync::mpsc::SyncSender<ThinkingWriteCmd> {
    THINKING_WRITE_TX.get_or_init(|| {
        let cap = crate::proxy::cache_profile().queue_cap.max(256);
        let (tx, rx) = std::sync::mpsc::sync_channel::<ThinkingWriteCmd>(cap);
        let _ = std::thread::Builder::new()
            .name("ag-thinking-writer".to_string())
            .spawn(move || run_thinking_writer_loop(rx));
        tx
    })
}

fn run_thinking_writer_loop(rx: std::sync::mpsc::Receiver<ThinkingWriteCmd>) {
    while let Ok(cmd) = rx.recv() {
        match cmd {
            ThinkingWriteCmd::SaveRecord {
                epoch,
                db_path,
                session_key,
                fingerprint,
                thought,
                signature,
                tool_ids,
                tool_names,
                visible,
                context_anchor,
            } => {
                if epoch >= THINKING_CLEAR_EPOCH.load(Ordering::Acquire) {
                    match thinking_db_at_raw(&db_path) {
                        Ok(conn) => {
                            // Double-check clear epoch after acquiring THINKING_DB lock so a clear
                            // running concurrently with our command cannot be resurrected.
                            if epoch >= THINKING_CLEAR_EPOCH.load(Ordering::Acquire) {
                                if let Err(e) = save_thinking_record_on_conn(
                                    &conn,
                                    &session_key,
                                    &fingerprint,
                                    &thought,
                                    signature.as_deref(),
                                    &tool_ids,
                                    &tool_names,
                                    &visible,
                                    context_anchor.as_deref(),
                                ) {
                                    tracing::debug!(
                                        "[ThinkingWriter] Failed async save for {}: {}",
                                        session_key,
                                        e
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                "[ThinkingWriter] Failed to open thinking db for save ({}): {}",
                                db_path.display(),
                                e
                            );
                        }
                    }
                }
                PENDING_THINKING_WRITES.fetch_sub(1, Ordering::Release);
            }
            ThinkingWriteCmd::TouchSession {
                epoch,
                db_path,
                session_key,
            } => {
                if epoch >= THINKING_CLEAR_EPOCH.load(Ordering::Acquire) {
                    match thinking_db_at_raw(&db_path) {
                        Ok(conn) => {
                            if epoch >= THINKING_CLEAR_EPOCH.load(Ordering::Acquire) {
                                let _ = touch_thinking_session_on_conn(&conn, &session_key);
                            }
                        }
                        Err(e) => {
                            tracing::debug!(
                                "[ThinkingWriter] Failed to open thinking db for touch ({}): {}",
                                db_path.display(),
                                e
                            );
                        }
                    }
                }
                PENDING_THINKING_WRITES.fetch_sub(1, Ordering::Release);
            }
            ThinkingWriteCmd::HealCausalId {
                epoch,
                db_path,
                rec_id,
                causal_id,
            } => {
                if epoch >= THINKING_CLEAR_EPOCH.load(Ordering::Acquire) {
                    match thinking_db_at_raw(&db_path) {
                        Ok(conn) => {
                            if epoch >= THINKING_CLEAR_EPOCH.load(Ordering::Acquire) {
                                let _ = conn.execute(
                                    "UPDATE thinking_records SET causal_tool_id = ?1 WHERE id = ?2 AND causal_tool_id IS NULL",
                                    params![causal_id, rec_id],
                                );
                            }
                        }
                        Err(e) => {
                            tracing::debug!(
                                "[ThinkingWriter] Failed to open thinking db for heal_causal_id ({}): {}",
                                db_path.display(),
                                e
                            );
                        }
                    }
                }
                PENDING_THINKING_WRITES.fetch_sub(1, Ordering::Release);
            }
            ThinkingWriteCmd::HealSignature {
                epoch,
                db_path,
                rec_id,
                signature,
            } => {
                if epoch >= THINKING_CLEAR_EPOCH.load(Ordering::Acquire) {
                    match thinking_db_at_raw(&db_path) {
                        Ok(conn) => {
                            if epoch >= THINKING_CLEAR_EPOCH.load(Ordering::Acquire) {
                                let _ = conn.execute(
                                    "UPDATE thinking_records SET signature = ?1 WHERE id = ?2",
                                    params![signature, rec_id],
                                );
                            }
                        }
                        Err(e) => {
                            tracing::debug!(
                                "[ThinkingWriter] Failed to open thinking db for heal_signature ({}): {}",
                                db_path.display(),
                                e
                            );
                        }
                    }
                }
                PENDING_THINKING_WRITES.fetch_sub(1, Ordering::Release);
            }
            ThinkingWriteCmd::Flush(ack) => {
                let _ = ack.send(());
            }
        }
    }
}

/// 若后台 `ag-thinking-writer` 尚有未落盘写入，则等待其排空以保证读后写与删除顺序严格线性一致；
/// 稳态空闲时仅做一次无锁原子读（零开销）。全链路（入队 + 等待 ACK）均受 5 秒上限约束，永不无限阻塞。
pub fn flush_thinking_writes() {
    if PENDING_THINKING_WRITES.load(Ordering::Acquire) == 0 {
        return;
    }
    let Some(tx) = THINKING_WRITE_TX.get() else {
        return;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel(1);
    let mut cmd = ThinkingWriteCmd::Flush(ack_tx);
    loop {
        match tx.try_send(cmd) {
            Ok(()) => {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if !remaining.is_zero() {
                    let _ = ack_rx.recv_timeout(remaining);
                }
                return;
            }
            Err(std::sync::mpsc::TrySendError::Full(returned)) => {
                if std::time::Instant::now() >= deadline {
                    tracing::warn!("[ThinkingWriter] Timed out enqueueing Flush barrier");
                    return;
                }
                cmd = returned;
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return,
        }
    }
}

/// 非阻塞投递思考记录持久化至后台 `ag-thinking-writer` 线程（Tokio 热路径零同步磁盘阻塞）。
#[allow(clippy::too_many_arguments)]
pub fn enqueue_thinking_save_with_anchor(
    session_key: &str,
    fingerprint: &str,
    thought: &str,
    signature: Option<&str>,
    tool_ids: &[String],
    tool_names: &[String],
    visible: &str,
    context_anchor: Option<&str>,
) {
    if session_key.is_empty() {
        return;
    }
    let Ok(db_path) = get_thinking_db_path() else {
        return;
    };
    let epoch = THINKING_CLEAR_EPOCH.load(Ordering::Acquire);
    let cmd = ThinkingWriteCmd::SaveRecord {
        epoch,
        db_path,
        session_key: session_key.to_string(),
        fingerprint: fingerprint.to_string(),
        thought: thought.to_string(),
        signature: signature.map(str::to_string),
        tool_ids: tool_ids.to_vec(),
        tool_names: tool_names.to_vec(),
        visible: visible.to_string(),
        context_anchor: context_anchor.map(str::to_string),
    };
    PENDING_THINKING_WRITES.fetch_add(1, Ordering::AcqRel);
    if let Err(err) = thinking_writer_tx().try_send(cmd) {
        PENDING_THINKING_WRITES.fetch_sub(1, Ordering::Release);
        tracing::debug!(
            "[ThinkingWriter] Queue full, skipping background save for {}: {}",
            session_key,
            err
        );
    }
}

/// 非阻塞投递会话活跃时间戳刷新至后台 `ag-thinking-writer` 线程。
pub fn enqueue_touch_thinking_session(session_key: &str) {
    if session_key.is_empty() {
        return;
    }
    let Ok(db_path) = get_thinking_db_path() else {
        return;
    };
    let epoch = THINKING_CLEAR_EPOCH.load(Ordering::Acquire);
    let cmd = ThinkingWriteCmd::TouchSession {
        epoch,
        db_path,
        session_key: session_key.to_string(),
    };
    PENDING_THINKING_WRITES.fetch_add(1, Ordering::AcqRel);
    if thinking_writer_tx().try_send(cmd).is_err() {
        PENDING_THINKING_WRITES.fetch_sub(1, Ordering::Release);
    }
}

fn enqueue_thinking_heal_causal_id(db_path: &PathBuf, rec_id: i64, causal_id: &str) {
    let epoch = THINKING_CLEAR_EPOCH.load(Ordering::Acquire);
    let cmd = ThinkingWriteCmd::HealCausalId {
        epoch,
        db_path: db_path.clone(),
        rec_id,
        causal_id: causal_id.to_string(),
    };
    PENDING_THINKING_WRITES.fetch_add(1, Ordering::AcqRel);
    if thinking_writer_tx().try_send(cmd).is_err() {
        PENDING_THINKING_WRITES.fetch_sub(1, Ordering::Release);
    }
}

fn enqueue_thinking_heal_signature(db_path: &PathBuf, rec_id: i64, signature: &str) {
    let epoch = THINKING_CLEAR_EPOCH.load(Ordering::Acquire);
    let cmd = ThinkingWriteCmd::HealSignature {
        epoch,
        db_path: db_path.clone(),
        rec_id,
        signature: signature.to_string(),
    };
    PENDING_THINKING_WRITES.fetch_add(1, Ordering::AcqRel);
    if thinking_writer_tx().try_send(cmd).is_err() {
        PENDING_THINKING_WRITES.fetch_sub(1, Ordering::Release);
    }
}

pub struct ThinkingDbGuard(MutexGuard<'static, Option<(PathBuf, Connection)>>);

impl std::ops::Deref for ThinkingDbGuard {
    type Target = Connection;
    fn deref(&self) -> &Self::Target {
        &self.0.as_ref().expect("thinking db connection").1
    }
}

impl std::ops::DerefMut for ThinkingDbGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0.as_mut().expect("thinking db connection").1
    }
}

fn thinking_db_at_raw(db_path: &PathBuf) -> Result<ThinkingDbGuard, String> {
    let slot = THINKING_DB.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().map_err(|e| format!("thinking db lock: {e}"))?;
    if guard.as_ref().map(|(p, _)| p) != Some(db_path) {
        let conn = open_thinking_db_at(db_path)?;
        *guard = Some((db_path.clone(), conn));
    }
    Ok(ThinkingDbGuard(guard))
}

/// Process-lifetime write connection to thinking_store.db.
/// Flushes pending async writes before acquiring the write lock so synchronous
/// deletes/purges never reorder ahead of enqueued saves.
fn thinking_db() -> Result<ThinkingDbGuard, String> {
    flush_thinking_writes();
    let db_path = get_thinking_db_path()?;
    thinking_db_at_raw(&db_path)
}

fn thinking_read_pool(db_path: &PathBuf) -> Result<Arc<ThinkingReadPool>, String> {
    let pool_size = crate::proxy::cache_profile().read_pool_size.max(2);
    // Fast path: pool already initialized for this exact db_path & size
    {
        let guard = THINKING_READ_POOL
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(pool) = guard.as_ref() {
            if &pool.path == db_path && pool.conns.len() == pool_size {
                return Ok(Arc::clone(pool));
            }
        }
    }

    // Slow path (once per data_dir): ALWAYS ensure WAL pragmas & schema migrations have run
    // before opening read-only connections — even when an older thinking_store.db already exists.
    {
        let _ = thinking_db_at_raw(db_path)?;
    }

    let mut guard = THINKING_READ_POOL
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let need_init = match guard.as_ref() {
        Some(pool) => &pool.path != db_path || pool.conns.len() != pool_size,
        None => true,
    };
    if need_init {
        let mut conns = Vec::with_capacity(pool_size);
        for _ in 0..pool_size {
            let conn = Connection::open_with_flags(
                db_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|e| e.to_string())?;
            conn.busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|e| e.to_string())?;
            let _ = conn.pragma_update(None, "cache_size", -8000);
            conns.push(Arc::new(Mutex::new(conn)));
        }
        *guard = Some(Arc::new(ThinkingReadPool {
            path: db_path.clone(),
            conns,
            next: AtomicUsize::new(0),
        }));
    }
    Ok(Arc::clone(guard.as_ref().expect("thinking read pool")))
}

fn with_thinking_read_conn<F, T>(f: F) -> Result<T, String>
where
    F: FnOnce(&Connection, &PathBuf) -> Result<T, String>,
{
    flush_thinking_writes();
    let db_path = get_thinking_db_path()?;
    let pool = thinking_read_pool(&db_path)?;
    let idx = pool.next.fetch_add(1, Ordering::Relaxed) % pool.conns.len();
    let conn = pool.conns[idx]
        .lock()
        .map_err(|e| format!("thinking read conn lock: {e}"))?;
    f(&conn, &db_path)
}

fn mark_thinking_imported(conn: &Connection) {
    let _ = conn.execute(
        "INSERT OR REPLACE INTO thinking_meta (k, v) VALUES ('imported_from_proxy_logs', '1')",
        [],
    );
}

/// Copy old thinking rows out of proxy_logs.db into thinking_store.db.
/// Never deletes the log DB. Old uncompressed rows stay readable via unpack_thought.
fn migrate_thinking_from_logs() -> Result<(), String> {
    let conn = thinking_db()?;
    let imported: Option<String> = conn
        .query_row(
            "SELECT v FROM thinking_meta WHERE k = 'imported_from_proxy_logs'",
            [],
            |r| r.get(0),
        )
        .ok();
    if imported.as_deref() == Some("1") {
        return Ok(());
    }

    let logs_path = get_proxy_db_path()?;
    if !logs_path.exists() {
        mark_thinking_imported(&conn);
        return Ok(());
    }

    let escaped = logs_path
        .to_string_lossy()
        .replace('\\', "/")
        .replace('\'', "''");
    if conn
        .execute(&format!("ATTACH DATABASE '{}' AS logs", escaped), [])
        .is_err()
    {
        return Ok(());
    }

    let has_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM logs.sqlite_master WHERE type='table' AND name='thinking_records'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);

    if has_table == 0 {
        let _ = conn.execute("DETACH DATABASE logs", []);
        mark_thinking_imported(&conn);
        return Ok(());
    }

    // Copy only rows not already present. Do not gzip/rewrite on import — that
    // would stall HDD by touching every old thought blob at startup.
    let copy_with_accessed = "INSERT INTO thinking_records (session_key, fingerprint, thought, signature, tool_ids, tool_names, visible, created_at, last_accessed)
             SELECT src.session_key, src.fingerprint, src.thought, src.signature, src.tool_ids, src.tool_names, src.visible, src.created_at,
                    COALESCE(src.last_accessed, src.created_at)
             FROM logs.thinking_records src
             WHERE NOT EXISTS (
                SELECT 1 FROM thinking_records t
                WHERE t.session_key = src.session_key
                  AND t.fingerprint = src.fingerprint
                  AND t.created_at = src.created_at
             )";
    let copy_basic = "INSERT INTO thinking_records (session_key, fingerprint, thought, signature, tool_ids, tool_names, visible, created_at, last_accessed)
             SELECT src.session_key, src.fingerprint, src.thought, src.signature, src.tool_ids, src.tool_names, src.visible, src.created_at, src.created_at
             FROM logs.thinking_records src
             WHERE NOT EXISTS (
                SELECT 1 FROM thinking_records t
                WHERE t.session_key = src.session_key
                  AND t.fingerprint = src.fingerprint
                  AND t.created_at = src.created_at
             )";
    let copied = match conn.execute(copy_with_accessed, []) {
        Ok(n) => n,
        Err(_) => {
            match conn.execute(copy_basic, []) {
                Ok(n) => n,
                Err(e) => {
                    let _ = conn.execute("DETACH DATABASE logs", []);
                    tracing::warn!("[ThinkingStore] Import from proxy_logs.db failed (will retry next start): {e}");
                    return Ok(());
                }
            }
        }
    };
    let _ = conn.execute(
        "INSERT OR IGNORE INTO thinking_sessions (session_key, last_accessed)
         SELECT session_key, MAX(created_at) FROM thinking_records GROUP BY session_key",
        [],
    );
    let _ = conn.execute("DETACH DATABASE logs", []);
    mark_thinking_imported(&conn);
    if copied > 0 {
        tracing::info!(
            "[ThinkingStore] Imported {} thinking row(s) from proxy_logs.db (old file kept as backup)",
            copied
        );
    }
    Ok(())
}

pub fn init_db() -> Result<(), String> {
    let conn = Connection::open(get_proxy_db_path()?).map_err(|e| e.to_string())?;
    // Must precede WAL for new databases. Upgrade legacy databases if auto_vacuum is 0.
    let auto_vacuum: i64 = conn
        .pragma_query_value(None, "auto_vacuum", |r| r.get(0))
        .unwrap_or(0);
    if auto_vacuum == 0 {
        let _ = conn.pragma_update(None, "auto_vacuum", "INCREMENTAL");
        let _ = conn.execute("VACUUM", []);
    }
    apply_fast_pragmas(&conn)?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS request_logs (
            id TEXT PRIMARY KEY,
            timestamp INTEGER,
            method TEXT,
            url TEXT,
            status INTEGER,
            duration INTEGER,
            model TEXT,
            error TEXT
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Try to add new columns (ignore errors if they exist)
    let _ = conn.execute("ALTER TABLE request_logs ADD COLUMN request_body TEXT", []);
    let _ = conn.execute(
        "ALTER TABLE request_logs ADD COLUMN upstream_request_body TEXT",
        [],
    );
    let _ = conn.execute("ALTER TABLE request_logs ADD COLUMN response_body TEXT", []);
    let _ = conn.execute(
        "ALTER TABLE request_logs ADD COLUMN input_tokens INTEGER",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE request_logs ADD COLUMN output_tokens INTEGER",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE request_logs ADD COLUMN cached_tokens INTEGER",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE request_logs ADD COLUMN reasoning_tokens INTEGER",
        [],
    );
    let _ = conn.execute("ALTER TABLE request_logs ADD COLUMN account_email TEXT", []);
    let _ = conn.execute("ALTER TABLE request_logs ADD COLUMN mapped_model TEXT", []);
    let _ = conn.execute("ALTER TABLE request_logs ADD COLUMN protocol TEXT", []);
    let _ = conn.execute("ALTER TABLE request_logs ADD COLUMN client_ip TEXT", []);
    let _ = conn.execute("ALTER TABLE request_logs ADD COLUMN username TEXT", []);
    let _ = conn.execute(
        "ALTER TABLE request_logs ADD COLUMN request_headers TEXT",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE request_logs ADD COLUMN upstream_request_headers TEXT",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE request_logs ADD COLUMN response_headers TEXT",
        [],
    );
    let _ = conn.execute("ALTER TABLE request_logs ADD COLUMN session_id TEXT", []);
    let _ = conn.execute(
        "ALTER TABLE request_logs ADD COLUMN upstream_model TEXT",
        [],
    );

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_timestamp ON request_logs (timestamp DESC)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Add status index for faster stats queries
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_status ON request_logs (status)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // 高效复合索引：状态与时间戳倒序（针对错误筛选与分页排序，极大提升大数据量下的响应速度）
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_status_timestamp ON request_logs (status, timestamp DESC)",
        [],
    );

    // 复合索引：模型与时间戳倒序（针对模型级日志过滤与排序）
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_model_timestamp ON request_logs (model, timestamp DESC)",
        [],
    );

    // 复合索引：账号邮箱与时间戳倒序（针对多用户/多账号过滤）
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_account_timestamp ON request_logs (account_email, timestamp DESC)",
        [],
    );

    // 复合索引：客户端IP与时间戳倒序（针对安全审计与IP过滤）
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_client_ip_timestamp ON request_logs (client_ip, timestamp DESC)",
        [],
    );

    // 复合索引：用户名与时间戳倒序
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_username_timestamp ON request_logs (username, timestamp DESC)",
        [],
    );

    // 复合索引：会话与时间戳倒序（针对会话粒度运维分析）
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_session_timestamp ON request_logs (session_id, timestamp DESC)",
        [],
    );

    // 单列索引：协议类型
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_protocol ON request_logs (protocol)",
        [],
    );

    // 单列索引：请求方法
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_method ON request_logs (method)",
        [],
    );

    // 持久化工具签名表 (支持代理重启后根据 tool_id 秒级恢复真实加密签名)
    conn.execute(
        "CREATE TABLE IF NOT EXISTS tool_signatures (
            tool_id TEXT PRIMARY KEY,
            signature TEXT NOT NULL,
            created_at INTEGER NOT NULL
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_tool_sig_created ON tool_signatures (created_at DESC)",
        [],
    );
    let profile = crate::proxy::cache_profile();
    let _ = prune_tool_signatures(&conn, profile.max_rows, profile.retention_days);

    drop(conn);
    migrate_thinking_from_logs()?;

    Ok(())
}

// SQLite preserves BLOB vs TEXT, so even legacy text starting with a magic prefix is safe.
const MAX_PACKED_BODY: usize = 16 * 1024 * 1024;
fn encode_body(body: Option<String>, enabled: bool) -> rusqlite::types::Value {
    use rusqlite::types::Value;
    let Some(text) = body else { return Value::Null };
    if enabled && (8192..=MAX_PACKED_BODY).contains(&text.len()) {
        let mut encoder = GzEncoder::new(b"AGL1".to_vec(), Compression::fast());
        if encoder.write_all(text.as_bytes()).is_ok() {
            if let Ok(bytes) = encoder.finish() {
                if bytes.len() < text.len() - text.len() / 8 {
                    return Value::Blob(bytes);
                }
            }
        }
    }
    Value::Text(text)
}
fn read_body(row: &rusqlite::Row, index: usize) -> rusqlite::Result<Option<String>> {
    let rusqlite::types::ValueRef::Blob(bytes) = row.get_ref(index)? else {
        return row.get(index);
    };
    let bad = || {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Blob,
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid compressed proxy body",
            )
            .into(),
        )
    };
    let mut decoder = flate2::bufread::GzDecoder::new(bytes.strip_prefix(b"AGL1").ok_or_else(bad)?);
    let mut text = String::new();
    (&mut decoder)
        .take(MAX_PACKED_BODY as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|_| bad())?;
    if text.len() > MAX_PACKED_BODY || !decoder.get_ref().is_empty() {
        return Err(bad());
    }
    Ok(Some(text))
}

fn map_request_log_row(row: &rusqlite::Row) -> rusqlite::Result<ProxyRequestLog> {
    Ok(ProxyRequestLog {
        id: row.get(0)?,
        timestamp: row.get(1)?,
        method: row.get(2)?,
        url: row.get(3)?,
        status: row.get(4)?,
        duration: row.get(5)?,
        model: row.get(6)?,
        error: row.get(7)?,
        request_body: read_body(row, 8)?,
        upstream_request_body: read_body(row, 9)?,
        response_body: read_body(row, 10)?,
        input_tokens: row.get(11).unwrap_or(None),
        output_tokens: row.get(12).unwrap_or(None),
        cached_tokens: row.get(13).unwrap_or(None),
        reasoning_tokens: row.get(14).unwrap_or(None),
        account_email: row.get(15).unwrap_or(None),
        mapped_model: row.get(16).unwrap_or(None),
        protocol: row.get(17).unwrap_or(None),
        client_ip: row.get(18).unwrap_or(None),
        username: row.get(19).unwrap_or(None),
        request_headers: row.get(20).unwrap_or(None),
        upstream_request_headers: row.get(21).unwrap_or(None),
        response_headers: row.get(22).unwrap_or(None),
        session_id: row.get(23).unwrap_or(None),
        upstream_model: row
            .get::<_, Option<String>>("upstream_model")
            .ok()
            .flatten(),
    })
}

pub const MAX_TOOL_SIGNATURES_ROWS: usize = 10_000;
pub const TOOL_SIGNATURES_TTL_DAYS: i64 = 10;

/// 淘汰与修剪 tool_signatures 表（限制 10,000 行与 10 天滑动 TTL 淘汰）
pub fn prune_tool_signatures(
    conn: &Connection,
    max_rows: usize,
    ttl_days: i64,
) -> Result<usize, String> {
    const PRUNE_BATCH: i64 = 1000;
    const MAX_PRUNE_BATCHES: usize = 20;
    let mut total_deleted = 0;

    // 1. TTL 淘汰：按“最后使用时间”（created_at 现在表示 last-used）分批清理，避免长事务阻塞写锁
    if ttl_days > 0 {
        let cutoff = chrono::Utc::now().timestamp_millis() - (ttl_days * 24 * 3600 * 1000);
        for _ in 0..MAX_PRUNE_BATCHES {
            let deleted = conn
                .execute(
                    "DELETE FROM tool_signatures WHERE tool_id IN (
                        SELECT tool_id FROM tool_signatures WHERE created_at < ?1 LIMIT ?2
                    )",
                    params![cutoff, PRUNE_BATCH],
                )
                .map_err(|e| e.to_string())?;
            total_deleted += deleted;
            if (deleted as i64) < PRUNE_BATCH {
                break;
            }
        }
    }

    // 2. 数量上限淘汰：按最后使用时间最旧的分批淘汰，保留热/活跃签名
    if max_rows > 0 {
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM tool_signatures", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if count > max_rows as i64 {
            let mut excess = count - max_rows as i64;
            for _ in 0..MAX_PRUNE_BATCHES {
                let batch = excess.min(PRUNE_BATCH);
                let deleted = conn
                    .execute(
                        "DELETE FROM tool_signatures WHERE tool_id IN (
                            SELECT tool_id FROM tool_signatures ORDER BY created_at ASC LIMIT ?1
                        )",
                        params![batch],
                    )
                    .map_err(|e| e.to_string())?;
                total_deleted += deleted;
                excess -= deleted as i64;
                if deleted == 0 || excess <= 0 {
                    break;
                }
            }
        }
    }

    Ok(total_deleted)
}

#[inline]
pub(crate) fn current_tool_sig_epochs(tool_id: &str) -> (u64, u64) {
    let global_epoch = TOOL_SIG_GLOBAL_EPOCH.load(Ordering::Acquire);
    let norm_id = crate::proxy::common::utils::normalize_tool_id(tool_id);
    let key_epoch = TOOL_SIG_KEY_EPOCHS
        .get()
        .and_then(|map| map.get(norm_id.as_ref()).map(|v| *v))
        .unwrap_or(0);
    (global_epoch, key_epoch)
}

#[inline]
fn bump_tool_sig_global_epoch() {
    if let Some(map) = TOOL_SIG_KEY_EPOCHS.get() {
        map.clear();
    }
    TOOL_SIG_GLOBAL_EPOCH.fetch_add(1, Ordering::AcqRel);
}

fn bump_tool_sig_key_epoch(norm_id: &str) {
    let next_epoch = TOOL_SIG_KEY_EPOCH_SEQ.fetch_add(1, Ordering::AcqRel);
    let map = TOOL_SIG_KEY_EPOCHS.get_or_init(DashMap::new);
    if map.len() >= MAX_TOOL_SIGNATURES_ROWS * 2 && !map.contains_key(norm_id) {
        map.clear();
        TOOL_SIG_GLOBAL_EPOCH.fetch_add(1, Ordering::AcqRel);
    }
    map.insert(norm_id.to_string(), next_epoch);
}

fn with_tool_signature_write_db<T, F>(f: F) -> Result<T, String>
where
    F: FnOnce(&mut ToolSignatureWriteDb) -> Result<T, String>,
{
    let db_path = get_proxy_db_path()?;
    let mut guard = TOOL_SIGNATURE_WRITE_DB
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().map(|s| &s.path) != Some(&db_path) {
        let conn = Connection::open(&db_path).map_err(|e| e.to_string())?;
        apply_fast_pragmas(&conn)?;
        let now_ms = chrono::Utc::now().timestamp_millis().max(1);
        *guard = Some(ToolSignatureWriteDb {
            path: db_path,
            conn,
            writes_since_prune: 0,
            last_prune_ms: now_ms,
        });
    }
    let state = guard
        .as_mut()
        .ok_or_else(|| "tool signature write db was not initialized".to_string())?;
    f(state)
}

fn maybe_prune_tool_signatures(state: &mut ToolSignatureWriteDb, added_writes: usize, now_ms: i64) {
    state.writes_since_prune = state.writes_since_prune.saturating_add(added_writes);
    let should_prune = state.last_prune_ms == 0
        || state.writes_since_prune >= TOOL_SIG_PRUNE_WRITE_INTERVAL
        || now_ms.saturating_sub(state.last_prune_ms) >= TOOL_SIG_PRUNE_TIME_INTERVAL_MS;
    if should_prune {
        let profile = crate::proxy::cache_profile();
        let _ = prune_tool_signatures(&state.conn, profile.max_rows, profile.retention_days);
        state.writes_since_prune = 0;
        state.last_prune_ms = now_ms.max(1);
    }
}

pub fn save_tool_signature(tool_id: &str, signature: &str) -> Result<(), String> {
    if tool_id.is_empty() || signature.is_empty() {
        return Ok(());
    }
    let norm_id = crate::proxy::common::utils::normalize_tool_id(tool_id);
    let healed_sig = match normalize_and_heal_signature(signature) {
        Some(s) => s,
        None => return Ok(()),
    };
    let now = chrono::Utc::now().timestamp_millis();
    with_tool_signature_write_db(|state| {
        {
            let mut stmt = state
                .conn
                .prepare_cached(
                    "INSERT OR REPLACE INTO tool_signatures (tool_id, signature, created_at) VALUES (?1, ?2, ?3)",
                )
                .map_err(|e| e.to_string())?;
            stmt.execute(params![norm_id.as_ref(), healed_sig, now])
                .map_err(|e| e.to_string())?;
        }
        bump_tool_sig_key_epoch(norm_id.as_ref());
        maybe_prune_tool_signatures(state, 1, now);
        Ok(())
    })
}

pub fn save_tool_signatures_batch_if_current(
    entries: &[(String, String, u64)],
) -> Result<usize, String> {
    if entries.is_empty() {
        return Ok(0);
    }
    let mut normalized = Vec::with_capacity(entries.len());
    for (tool_id, signature, seq) in entries {
        if tool_id.is_empty() || signature.is_empty() {
            continue;
        }
        if !crate::proxy::SignatureCache::is_persist_entry_current(tool_id, *seq) {
            continue;
        }
        if let Some(healed_sig) = normalize_and_heal_signature(signature) {
            let norm_id = crate::proxy::common::utils::normalize_tool_id(tool_id).into_owned();
            normalized.push((norm_id, healed_sig, *seq));
        }
    }
    if normalized.is_empty() {
        return Ok(0);
    }

    let now = chrono::Utc::now().timestamp_millis();
    with_tool_signature_write_db(|state| {
        let mut written_ids = Vec::with_capacity(normalized.len());
        {
            let tx = state
                .conn
                .unchecked_transaction()
                .map_err(|e| e.to_string())?;
            {
                let mut stmt = tx
                    .prepare_cached(
                        "INSERT OR REPLACE INTO tool_signatures (tool_id, signature, created_at) VALUES (?1, ?2, ?3)",
                    )
                    .map_err(|e| e.to_string())?;
                for (id, sig, seq) in &normalized {
                    if crate::proxy::SignatureCache::is_persist_entry_current(id, *seq) {
                        stmt.execute(params![id, sig, now])
                            .map_err(|e| e.to_string())?;
                        written_ids.push(id.as_str());
                    }
                }
            }
            tx.commit().map_err(|e| e.to_string())?;
        }
        let count = written_ids.len();
        if count > 0 {
            for id in written_ids {
                bump_tool_sig_key_epoch(id);
            }
            maybe_prune_tool_signatures(state, count, now);
        }
        Ok(count)
    })
}

#[cfg(test)]
pub fn save_tool_signatures_batch(entries: &[(String, String)]) -> Result<usize, String> {
    let tagged: Vec<(String, String, u64)> = entries
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                v.clone(),
                crate::proxy::SignatureCache::allocate_persist_seq_for_test(),
            )
        })
        .collect();
    save_tool_signatures_batch_if_current(&tagged)
}

/// 滑动续期：仅当最后使用时间超过 24h 时更新，避免每次使用都产生写放大。
pub fn touch_tool_signature(tool_id: &str, now_ms: i64) -> Result<usize, String> {
    if tool_id.is_empty() {
        return Ok(0);
    }
    let norm_id = crate::proxy::common::utils::normalize_tool_id(tool_id);
    let threshold = now_ms.saturating_sub(24 * 3600 * 1000);
    with_tool_signature_write_db(|state| {
        let mut stmt = state
            .conn
            .prepare_cached(
                "UPDATE tool_signatures SET created_at = ?1 WHERE tool_id = ?2 AND created_at < ?3",
            )
            .map_err(|e| e.to_string())?;
        stmt.execute(params![now_ms, norm_id.as_ref(), threshold])
            .map_err(|e| e.to_string())
    })
}

pub fn touch_tool_signatures_batch(entries: &[(String, i64)]) -> Result<usize, String> {
    if entries.is_empty() {
        return Ok(0);
    }
    with_tool_signature_write_db(|state| {
        let tx = state
            .conn
            .unchecked_transaction()
            .map_err(|e| e.to_string())?;
        let mut updated = 0usize;
        {
            let mut stmt = tx
                .prepare_cached(
                    "UPDATE tool_signatures SET created_at = ?1 WHERE tool_id = ?2 AND created_at < ?3",
                )
                .map_err(|e| e.to_string())?;
            for (tool_id, at) in entries {
                if tool_id.is_empty() {
                    continue;
                }
                let norm_id = crate::proxy::common::utils::normalize_tool_id(tool_id);
                let threshold = at.saturating_sub(24 * 3600 * 1000);
                updated += stmt
                    .execute(params![at, norm_id.as_ref(), threshold])
                    .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(updated)
    })
}

fn tool_sig_read_pool(db_path: &PathBuf) -> Result<Arc<ToolSigReadPool>, String> {
    let pool_size = crate::proxy::cache_profile().read_pool_size.max(1);
    let mut guard = TOOL_SIGNATURE_DB
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().map(|p| &p.path) != Some(db_path) {
        let mut conns = Vec::with_capacity(pool_size);
        for _ in 0..pool_size {
            let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|e| e.to_string())?;
            conn.busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|e| e.to_string())?;
            let _ = conn.pragma_update(None, "cache_size", -8000);
            conns.push(Arc::new(Mutex::new(conn)));
        }
        *guard = Some(Arc::new(ToolSigReadPool {
            path: db_path.clone(),
            conns,
            next: AtomicUsize::new(0),
        }));
    }
    Ok(guard
        .as_ref()
        .cloned()
        .ok_or_else(|| "tool signature read pool was not initialized".to_string())?)
}

pub fn load_tool_signature(tool_id: &str) -> Result<Option<String>, String> {
    if tool_id.is_empty() {
        return Ok(None);
    }
    let norm_id = crate::proxy::common::utils::normalize_tool_id(tool_id);
    let db_path = get_proxy_db_path()?;
    let pool = tool_sig_read_pool(&db_path)?;
    let idx = pool.next.fetch_add(1, Ordering::Relaxed) % pool.conns.len();
    let conn = pool.conns[idx].lock().unwrap_or_else(|e| e.into_inner());
    let mut stmt = conn
        .prepare_cached("SELECT signature FROM tool_signatures WHERE tool_id = ?1 LIMIT 1")
        .map_err(|e| e.to_string())?;
    let found: Option<String> = {
        let mut rows = stmt
            .query(params![norm_id.as_ref()])
            .map_err(|e| e.to_string())?;
        if let Some(row) = rows.next().map_err(|e| e.to_string())? {
            Some(row.get(0).map_err(|e| e.to_string())?)
        } else {
            None
        }
    };
    let found = if found.is_some() {
        found
    } else if norm_id.as_ref() != tool_id {
        let mut rows = stmt.query(params![tool_id]).map_err(|e| e.to_string())?;
        if let Some(row) = rows.next().map_err(|e| e.to_string())? {
            Some(row.get(0).map_err(|e| e.to_string())?)
        } else {
            None
        }
    } else {
        None
    };

    if let Some(sig) = found {
        if let Some(healed) = normalize_and_heal_signature(&sig) {
            if healed != sig {
                let _ = save_tool_signature(norm_id.as_ref(), &healed);
            }
            return Ok(Some(healed));
        }
    }
    Ok(None)
}

/// 批量读取签名：一个请求一次 IN 查询，避免逐工具点查 SQLite。
pub fn load_tool_signatures_batch(tool_ids: &[String]) -> Result<HashMap<String, String>, String> {
    if tool_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let db_path = get_proxy_db_path()?;
    let pool = tool_sig_read_pool(&db_path)?;
    let idx = pool.next.fetch_add(1, Ordering::Relaxed) % pool.conns.len();
    let conn = pool.conns[idx].lock().unwrap_or_else(|e| e.into_inner());

    let mut out = HashMap::new();
    for chunk in tool_ids.chunks(500) {
        if chunk.is_empty() {
            continue;
        }
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT tool_id, signature FROM tool_signatures WHERE tool_id IN ({})",
            placeholders
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                rusqlite::params_from_iter(chunk.iter().map(|s| s.as_str())),
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (id, sig) = row.map_err(|e| e.to_string())?;
            if let Some(healed) = normalize_and_heal_signature(&sig) {
                out.insert(id, healed);
            }
        }
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct PersistedThinkingRecord {
    pub fingerprint: String,
    pub thought: String,
    pub signature: Option<String>,
    pub tool_ids: Vec<String>,
    pub tool_names: Vec<String>,
    pub visible: String,
    pub context_anchor: String,
}

fn normalize_context_anchor_opt(anchor: Option<&str>) -> Option<&str> {
    anchor.filter(|a| !a.is_empty() && *a != "root")
}

pub fn save_thinking_record(
    session_key: &str,
    fingerprint: &str,
    thought: &str,
    signature: Option<&str>,
    tool_ids: &[String],
    tool_names: &[String],
    visible: &str,
) -> Result<(), String> {
    save_thinking_record_with_anchor(
        session_key,
        fingerprint,
        thought,
        signature,
        tool_ids,
        tool_names,
        visible,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn save_thinking_record_with_anchor(
    session_key: &str,
    fingerprint: &str,
    thought: &str,
    signature: Option<&str>,
    tool_ids: &[String],
    tool_names: &[String],
    visible: &str,
    context_anchor: Option<&str>,
) -> Result<(), String> {
    if session_key.is_empty() {
        return Ok(());
    }
    let conn = thinking_db()?;
    save_thinking_record_on_conn(
        &conn,
        session_key,
        fingerprint,
        thought,
        signature,
        tool_ids,
        tool_names,
        visible,
        context_anchor,
    )
}

#[allow(clippy::too_many_arguments)]
fn save_thinking_record_on_conn(
    conn: &Connection,
    session_key: &str,
    fingerprint: &str,
    thought: &str,
    signature: Option<&str>,
    tool_ids: &[String],
    _tool_names: &[String],
    visible: &str,
    context_anchor: Option<&str>,
) -> Result<(), String> {
    let now = chrono::Utc::now().timestamp_millis();
    let normalized_tool_ids: Vec<String> = tool_ids
        .iter()
        .map(|id| crate::proxy::common::utils::normalize_tool_id(id).into_owned())
        .collect();
    let tool_ids_json =
        serde_json::to_string(&normalized_tool_ids).unwrap_or_else(|_| "[]".to_string());
    let causal_tool_id = normalized_tool_ids
        .iter()
        .find(|id| is_synthetic_tool_id(id))
        .map(|s| s.as_str());
    let primary_tool_id = normalized_tool_ids.first().map(|s| s.as_str());
    let context_anchor_norm = normalize_context_anchor_opt(context_anchor);
    // tool_names / full visible for tool turns are reconstructable from the next
    // request JSON at fill time. Do not write them.
    let visible_persist = persist_visible(&normalized_tool_ids, visible);
    let packed_thought = pack_thought(thought);
    let signature = persist_signature(signature);

    // 智能防叠加与幂等查重：只允许合并/更新当前会话中的【最新一条】活跃轮次（流式碎片拼接或更长思考补齐）
    // 绝不能回溯更新历史早期轮次！
    let latest_row: Option<(
        i64,
        Vec<u8>,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    )> = conn
        .query_row(
            "SELECT id, thought, signature, fingerprint, primary_tool_id, causal_tool_id, context_anchor
             FROM thinking_records
             WHERE session_key = ?1
             ORDER BY id DESC LIMIT 1",
            params![session_key],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .ok();

    let existing_id: Option<(i64, String, Option<String>)> = match latest_row {
        Some((
            id,
            old_thought_raw,
            sig,
            ref last_fp,
            ref last_tool_id,
            ref last_causal_id,
            ref last_context_anchor,
        )) => {
            let old_thought = unpack_thought(&old_thought_raw);
            let is_match = if let Some(c_id) = causal_tool_id {
                last_causal_id.as_deref() == Some(c_id)
                    || last_tool_id.as_deref() == Some(c_id)
                    || last_causal_id
                        .as_deref()
                        .map(|s| crate::proxy::common::utils::normalize_tool_id(s))
                        .as_deref()
                        == Some(c_id)
                    || last_tool_id
                        .as_deref()
                        .map(|s| crate::proxy::common::utils::normalize_tool_id(s))
                        .as_deref()
                        == Some(c_id)
            } else if let Some(p_id) = primary_tool_id {
                last_tool_id.as_deref() == Some(p_id)
                    || last_tool_id
                        .as_deref()
                        .map(|s| crate::proxy::common::utils::normalize_tool_id(s))
                        .as_deref()
                        == Some(p_id)
            } else {
                let last_anchor_norm = normalize_context_anchor_opt(last_context_anchor.as_deref());
                let anchor_conflicts = match (last_anchor_norm, context_anchor_norm) {
                    (Some(a), Some(b)) => a != b,
                    _ => false,
                };
                // 防止相同纯文本但不同完成轮次（携带不同真实签名且非无锚点增量补齐）将上一轮签名覆写
                let healed_prev_sig = sig
                    .as_deref()
                    .and_then(normalize_and_heal_signature)
                    .or_else(|| sig.clone());
                let sig_conflicts = match (
                    healed_prev_sig
                        .as_deref()
                        .filter(|s| crate::proxy::thinking_store::is_real_signature(s)),
                    signature
                        .as_deref()
                        .filter(|s| crate::proxy::thinking_store::is_real_signature(s)),
                ) {
                    (Some(old_s), Some(new_s))
                        if !crate::proxy::thinking_store::signatures_match(old_s, new_s) =>
                    {
                        last_anchor_norm.is_some()
                            || context_anchor_norm.is_some()
                            || thought.len() <= old_thought.len()
                    }
                    _ => false,
                };
                last_fp == fingerprint
                    && last_tool_id.is_none()
                    && last_causal_id.is_none()
                    && !anchor_conflicts
                    && !sig_conflicts
            };
            if is_match {
                Some((id, old_thought, sig))
            } else {
                None
            }
        }
        None => None,
    };

    if let Some((id, old_thought, old_sig)) = existing_id {
        // 已存在记录：检查是否需要更新（防止将已有实质思考覆盖为占位符，但允许补全更长思考或有效签名）
        let incoming_has_meaningful_thought =
            !crate::proxy::thinking_store::is_placeholder_thought(thought)
                && !thought.trim().is_empty();
        let old_is_dummy = crate::proxy::thinking_store::is_placeholder_thought(&old_thought)
            || old_thought.trim().is_empty()
            || old_thought.len() <= 6;

        let should_update_thought = incoming_has_meaningful_thought || old_is_dummy;
        let healed_old_sig = old_sig.as_deref().and_then(normalize_and_heal_signature);
        let effective_sig = signature.as_deref().or(healed_old_sig.as_deref());

        if should_update_thought {
            let mut stmt = conn
                .prepare_cached(
                    "UPDATE thinking_records
                     SET thought = ?1, signature = ?2, tool_ids = ?3, visible = ?4, created_at = ?5, primary_tool_id = ?6, causal_tool_id = ?7, context_anchor = COALESCE(?8, context_anchor)
                     WHERE id = ?9",
                )
                .map_err(|e| e.to_string())?;
            stmt.execute(params![
                packed_thought.as_slice(),
                effective_sig,
                &tool_ids_json,
                visible_persist,
                now,
                primary_tool_id,
                causal_tool_id,
                context_anchor_norm,
                id,
            ])
            .map_err(|e| e.to_string())?;
        } else if (signature.is_some() && signature.as_deref() != old_sig.as_deref())
            || (healed_old_sig.as_deref() != old_sig.as_deref())
            || context_anchor_norm.is_some()
        {
            // 仅更新签名或补齐上下文锚点，保留已有的高质量实质思考（同时修复旧签名的脏数据）
            let mut stmt = conn
                .prepare_cached(
                    "UPDATE thinking_records
                     SET signature = ?1, created_at = ?2, context_anchor = COALESCE(?3, context_anchor)
                     WHERE id = ?4",
                )
                .map_err(|e| e.to_string())?;
            stmt.execute(params![effective_sig, now, context_anchor_norm, id])
                .map_err(|e| e.to_string())?;
        }
    } else {
        // 全新轮次：插入新记录（同时写入 primary_tool_id、causal_tool_id 与 context_anchor 列）
        let mut stmt = conn
            .prepare_cached(
                "INSERT INTO thinking_records (session_key, fingerprint, thought, signature, tool_ids, tool_names, visible, created_at, primary_tool_id, causal_tool_id, context_anchor)
                 VALUES (?1, ?2, ?3, ?4, ?5, '[]', ?6, ?7, ?8, ?9, ?10)",
            )
            .map_err(|e| e.to_string())?;
        stmt.execute(params![
            session_key,
            fingerprint,
            packed_thought.as_slice(),
            signature.as_deref(),
            &tool_ids_json,
            visible_persist,
            now,
            primary_tool_id,
            causal_tool_id,
            context_anchor_norm,
        ])
        .map_err(|e| e.to_string())?;
    }

    let mut session_stmt = conn
        .prepare_cached(
            "INSERT INTO thinking_sessions (session_key, last_accessed) VALUES (?1, ?2)
             ON CONFLICT(session_key) DO UPDATE SET last_accessed = excluded.last_accessed",
        )
        .map_err(|e| e.to_string())?;
    let _ = session_stmt.execute(params![session_key, now]);

    Ok(())
}

pub fn load_thinking_records(session_key: &str) -> Result<Vec<PersistedThinkingRecord>, String> {
    if session_key.is_empty() {
        return Ok(Vec::new());
    }
    with_thinking_read_conn(|conn, _db_path| {
        let mut stmt = conn
            .prepare_cached(
                "SELECT fingerprint, thought, signature, tool_ids, tool_names, visible, COALESCE(context_anchor, 'root')
                 FROM thinking_records
                 WHERE session_key = ?1
                 ORDER BY id ASC",
            )
            .map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(params![session_key], |row| {
                let fp: String = row.get(0)?;
                let thought_raw: Vec<u8> = row.get(1)?;
                let signature: Option<String> = row.get(2)?;
                let tool_ids_str: String = row.get(3)?;
                let tool_names_str: String = row.get(4)?;
                let visible: String = row.get(5)?;
                let context_anchor: String = row.get(6)?;
                Ok((
                    fp,
                    thought_raw,
                    signature,
                    tool_ids_str,
                    tool_names_str,
                    visible,
                    context_anchor,
                ))
            })
            .map_err(|e| e.to_string())?;

        let mut result = Vec::new();
        for row in rows {
            if let Ok((
                fp,
                thought_raw,
                signature,
                tool_ids_str,
                tool_names_str,
                visible,
                context_anchor,
            )) = row
            {
                let tool_ids: Vec<String> = serde_json::from_str(&tool_ids_str).unwrap_or_default();
                let tool_names: Vec<String> =
                    serde_json::from_str(&tool_names_str).unwrap_or_default();
                result.push(PersistedThinkingRecord {
                    fingerprint: fp,
                    thought: unpack_thought(&thought_raw),
                    signature: persist_signature(signature.as_deref()),
                    tool_ids,
                    tool_names,
                    visible,
                    context_anchor,
                });
            }
        }
        Ok(result)
    })
}

/// 根据 tool_id (因果伪哈希 ID 或原生 ID) 精准穿透点查历史思考
/// 采用双轨索引极速点查 + 老数据后台静默自愈机制（读池与写连接完全隔离）
pub fn load_thinking_by_tool_id(
    session_key: &str,
    tool_id: &str,
) -> Result<Option<PersistedThinkingRecord>, String> {
    if session_key.is_empty() || tool_id.is_empty() {
        return Ok(None);
    }
    let norm_id = crate::proxy::common::utils::normalize_tool_id(tool_id);
    let mut candidate_ids = vec![norm_id.as_ref()];
    if norm_id.as_ref() != tool_id {
        candidate_ids.push(tool_id);
    }

    with_thinking_read_conn(|conn, db_path| {
        for candidate in &candidate_ids {
            // 1. Track 1 (Fastest Path): 优先按因果伪哈希 ID 走 idx_thinking_rec_causal 专属局部索引 (0.02ms 纳秒级命中)
            let mut causal_stmt = conn
                .prepare_cached(
                    "SELECT id, fingerprint, thought, signature, tool_ids, tool_names, visible, COALESCE(context_anchor, 'root')
                     FROM thinking_records
                     WHERE session_key = ?1 AND causal_tool_id = ?2
                     ORDER BY id DESC LIMIT 1",
                )
                .map_err(|e| e.to_string())?;

            let mut causal_rows = causal_stmt
                .query(params![session_key, candidate])
                .map_err(|e| e.to_string())?;

            if let Some(row) = causal_rows.next().map_err(|e| e.to_string())? {
                let rec_id: i64 = row.get(0).map_err(|e| e.to_string())?;
                let fp: String = row.get(1).map_err(|e| e.to_string())?;
                let thought_raw: Vec<u8> = row.get(2).map_err(|e| e.to_string())?;
                let raw_signature: Option<String> = row.get(3).map_err(|e| e.to_string())?;
                let tool_ids_str: String = row.get(4).map_err(|e| e.to_string())?;
                let tool_names_str: String = row.get(5).map_err(|e| e.to_string())?;
                let visible: String = row.get(6).map_err(|e| e.to_string())?;
                let context_anchor: String = row.get(7).map_err(|e| e.to_string())?;
                let tool_ids: Vec<String> = serde_json::from_str(&tool_ids_str).unwrap_or_default();
                let tool_names: Vec<String> =
                    serde_json::from_str(&tool_names_str).unwrap_or_default();
                let healed_sig = persist_signature(raw_signature.as_deref());

                // 反向写回优化：异步投递至后台写线程自愈，不阻塞只读连接
                if let Some(ref h_sig) = healed_sig {
                    if raw_signature.as_ref() != Some(h_sig) {
                        enqueue_thinking_heal_signature(db_path, rec_id, h_sig);
                    }
                }

                return Ok(Some(PersistedThinkingRecord {
                    fingerprint: fp,
                    thought: unpack_thought(&thought_raw),
                    signature: healed_sig,
                    tool_ids,
                    tool_names,
                    visible,
                    context_anchor,
                }));
            }

            // 2. Track 2 (Legacy Path): 兼容旧版 primary_tool_id (走 idx_thinking_rec_tool 索引点查)
            let mut primary_stmt = conn
                .prepare_cached(
                    "SELECT id, fingerprint, thought, signature, tool_ids, tool_names, visible, COALESCE(context_anchor, 'root')
                     FROM thinking_records
                     WHERE session_key = ?1 AND primary_tool_id = ?2
                     ORDER BY id DESC LIMIT 1",
                )
                .map_err(|e| e.to_string())?;

            let mut primary_rows = primary_stmt
                .query(params![session_key, candidate])
                .map_err(|e| e.to_string())?;

            if let Some(row) = primary_rows.next().map_err(|e| e.to_string())? {
                let rec_id: i64 = row.get(0).map_err(|e| e.to_string())?;
                let fp: String = row.get(1).map_err(|e| e.to_string())?;
                let thought_raw: Vec<u8> = row.get(2).map_err(|e| e.to_string())?;
                let raw_signature: Option<String> = row.get(3).map_err(|e| e.to_string())?;
                let tool_ids_str: String = row.get(4).map_err(|e| e.to_string())?;
                let tool_names_str: String = row.get(5).map_err(|e| e.to_string())?;
                let visible: String = row.get(6).map_err(|e| e.to_string())?;
                let context_anchor: String = row.get(7).map_err(|e| e.to_string())?;
                let tool_ids: Vec<String> = serde_json::from_str(&tool_ids_str).unwrap_or_default();
                let tool_names: Vec<String> =
                    serde_json::from_str(&tool_names_str).unwrap_or_default();
                let healed_sig = persist_signature(raw_signature.as_deref());

                // 3. Track 3 (In-Place Self-Healing): 后台异步静默修复老数据
                if is_synthetic_tool_id(candidate) {
                    enqueue_thinking_heal_causal_id(db_path, rec_id, candidate);
                }
                if let Some(ref h_sig) = healed_sig {
                    if raw_signature.as_ref() != Some(h_sig) {
                        enqueue_thinking_heal_signature(db_path, rec_id, h_sig);
                    }
                }

                return Ok(Some(PersistedThinkingRecord {
                    fingerprint: fp,
                    thought: unpack_thought(&thought_raw),
                    signature: healed_sig,
                    tool_ids,
                    tool_names,
                    visible,
                    context_anchor,
                }));
            }

            // 4. Track 4 (Fallback Path): 极端情况兼容最古老旧记录 (tool_ids 列表内模糊包含)
            let pattern = format!("%\"{}\"%", candidate);
            let mut fallback_stmt = conn
                .prepare_cached(
                    "SELECT id, fingerprint, thought, signature, tool_ids, tool_names, visible, COALESCE(context_anchor, 'root')
                     FROM thinking_records
                     WHERE session_key = ?1 AND tool_ids LIKE ?2
                     ORDER BY id DESC LIMIT 1",
                )
                .map_err(|e| e.to_string())?;

            let mut fallback_rows = fallback_stmt
                .query(params![session_key, pattern])
                .map_err(|e| e.to_string())?;

            if let Some(row) = fallback_rows.next().map_err(|e| e.to_string())? {
                let rec_id: i64 = row.get(0).map_err(|e| e.to_string())?;
                let fp: String = row.get(1).map_err(|e| e.to_string())?;
                let thought_raw: Vec<u8> = row.get(2).map_err(|e| e.to_string())?;
                let raw_signature: Option<String> = row.get(3).map_err(|e| e.to_string())?;
                let tool_ids_str: String = row.get(4).map_err(|e| e.to_string())?;
                let tool_names_str: String = row.get(5).map_err(|e| e.to_string())?;
                let visible: String = row.get(6).map_err(|e| e.to_string())?;
                let context_anchor: String = row.get(7).map_err(|e| e.to_string())?;
                let tool_ids: Vec<String> = serde_json::from_str(&tool_ids_str).unwrap_or_default();
                let tool_names: Vec<String> =
                    serde_json::from_str(&tool_names_str).unwrap_or_default();
                let healed_sig = persist_signature(raw_signature.as_deref());

                if is_synthetic_tool_id(candidate) {
                    enqueue_thinking_heal_causal_id(db_path, rec_id, candidate);
                }
                if let Some(ref h_sig) = healed_sig {
                    if raw_signature.as_ref() != Some(h_sig) {
                        enqueue_thinking_heal_signature(db_path, rec_id, h_sig);
                    }
                }

                return Ok(Some(PersistedThinkingRecord {
                    fingerprint: fp,
                    thought: unpack_thought(&thought_raw),
                    signature: healed_sig,
                    tool_ids,
                    tool_names,
                    visible,
                    context_anchor,
                }));
            }
        }

        Ok(None)
    })
}

/// 根据 signature 精准穿透点查历史思考（利用 idx_thinking_rec_sig 索引 + 只读连接池）
pub fn load_thinking_by_signature(
    session_key: &str,
    signature: &str,
) -> Result<Option<PersistedThinkingRecord>, String> {
    if session_key.is_empty() || signature.is_empty() {
        return Ok(None);
    }
    with_thinking_read_conn(|conn, db_path| {
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, fingerprint, thought, signature, tool_ids, tool_names, visible, COALESCE(context_anchor, 'root')
                 FROM thinking_records
                 WHERE session_key = ?1 AND signature = ?2
                 ORDER BY id DESC LIMIT 1",
            )
            .map_err(|e| e.to_string())?;

        let mut rows = stmt
            .query(params![session_key, signature])
            .map_err(|e| e.to_string())?;

        if let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let rec_id: i64 = row.get(0).map_err(|e| e.to_string())?;
            let fp: String = row.get(1).map_err(|e| e.to_string())?;
            let thought_raw: Vec<u8> = row.get(2).map_err(|e| e.to_string())?;
            let raw_signature: Option<String> = row.get(3).map_err(|e| e.to_string())?;
            let tool_ids_str: String = row.get(4).map_err(|e| e.to_string())?;
            let tool_names_str: String = row.get(5).map_err(|e| e.to_string())?;
            let visible: String = row.get(6).map_err(|e| e.to_string())?;
            let context_anchor: String = row.get(7).map_err(|e| e.to_string())?;
            let tool_ids: Vec<String> = serde_json::from_str(&tool_ids_str).unwrap_or_default();
            let tool_names: Vec<String> = serde_json::from_str(&tool_names_str).unwrap_or_default();
            let healed_sig = persist_signature(raw_signature.as_deref());

            if let Some(ref h_sig) = healed_sig {
                if raw_signature.as_ref() != Some(h_sig) {
                    enqueue_thinking_heal_signature(db_path, rec_id, h_sig);
                }
            }

            Ok(Some(PersistedThinkingRecord {
                fingerprint: fp,
                thought: unpack_thought(&thought_raw),
                signature: healed_sig,
                tool_ids,
                tool_names,
                visible,
                context_anchor,
            }))
        } else {
            Ok(None)
        }
    })
}

/// 为 UI 展示层兜底提供：按会话查找最新记录中的权威签名 (支持带租户前缀的容错匹配)
pub fn lookup_latest_thinking_signature(session_id: &str) -> Option<String> {
    if session_id.trim().is_empty() {
        return None;
    }
    let conn = thinking_db().ok()?;
    let suffix = format!("%:{}", session_id.trim());
    let (id, raw_sig): (i64, String) = conn
        .query_row(
            "SELECT id, signature FROM thinking_records 
         WHERE (session_key = ?1 OR session_key LIKE ?2) 
           AND signature IS NOT NULL 
         ORDER BY id DESC LIMIT 1",
            rusqlite::params![session_id.trim(), suffix],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    let healed = normalize_and_heal_signature(&raw_sig);
    if let Some(ref h) = healed {
        if h != &raw_sig {
            let _ = conn.execute(
                "UPDATE thinking_records SET signature = ?1 WHERE id = ?2",
                rusqlite::params![h, id],
            );
        }
    }
    healed
}

/// 为 UI 展示层兜底提供：按思考内容片段模糊查找权威签名
/// 采用逆序扫描最新思考记录并自动解压 GZIP，杜绝 SQL LIKE 对二进制压缩 BLOB 检索失配
pub fn lookup_signature_by_thought_snippet(snippet: &str) -> Option<String> {
    let clean = snippet.trim();
    if clean.is_empty() {
        return None;
    }
    let conn = thinking_db().ok()?;
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, thought, signature FROM thinking_records
             WHERE signature IS NOT NULL
             ORDER BY id DESC LIMIT 50",
        )
        .ok()?;

    let rows = stmt
        .query_map([], |r| {
            let id: i64 = r.get(0)?;
            let thought_raw: Vec<u8> = r.get(1)?;
            let raw_sig: String = r.get(2)?;
            Ok((id, thought_raw, raw_sig))
        })
        .ok()?;

    for row in rows.flatten() {
        let (id, thought_raw, raw_sig) = row;
        let unpacked = unpack_thought(&thought_raw);
        if unpacked.contains(clean) {
            let healed = normalize_and_heal_signature(&raw_sig);
            if let Some(ref h) = healed {
                if h != &raw_sig {
                    let _ = conn.execute(
                        "UPDATE thinking_records SET signature = ?1 WHERE id = ?2",
                        rusqlite::params![h, id],
                    );
                }
            }
            return healed;
        }
    }
    None
}

/// 根据 fingerprint 精准穿透点查纯文本历史思考（利用 idx_thinking_rec_fp 索引）
pub fn load_thinking_by_fingerprint(
    session_key: &str,
    fingerprint: &str,
) -> Result<Option<PersistedThinkingRecord>, String> {
    load_thinking_by_fingerprint_with_anchor(session_key, fingerprint, None)
}

/// 根据 fingerprint 与可选的前置因果锚点精准穿透点查纯文本历史思考（只读连接池）
pub fn load_thinking_by_fingerprint_with_anchor(
    session_key: &str,
    fingerprint: &str,
    context_anchor: Option<&str>,
) -> Result<Option<PersistedThinkingRecord>, String> {
    if session_key.is_empty() || fingerprint.is_empty() {
        return Ok(None);
    }
    let anchor_norm = normalize_context_anchor_opt(context_anchor);

    with_thinking_read_conn(|conn, db_path| {
        let decode_row = |row: &rusqlite::Row<'_>| -> Result<(i64, PersistedThinkingRecord, Option<String>), String> {
            let rec_id: i64 = row.get(0).map_err(|e| e.to_string())?;
            let fp: String = row.get(1).map_err(|e| e.to_string())?;
            let thought_raw: Vec<u8> = row.get(2).map_err(|e| e.to_string())?;
            let raw_signature: Option<String> = row.get(3).map_err(|e| e.to_string())?;
            let tool_ids_str: String = row.get(4).map_err(|e| e.to_string())?;
            let tool_names_str: String = row.get(5).map_err(|e| e.to_string())?;
            let visible: String = row.get(6).map_err(|e| e.to_string())?;
            let row_anchor: String = row.get(7).map_err(|e| e.to_string())?;
            let tool_ids: Vec<String> = serde_json::from_str(&tool_ids_str).unwrap_or_default();
            let tool_names: Vec<String> = serde_json::from_str(&tool_names_str).unwrap_or_default();
            let healed_sig = persist_signature(raw_signature.as_deref());
            Ok((
                rec_id,
                PersistedThinkingRecord {
                    fingerprint: fp,
                    thought: unpack_thought(&thought_raw),
                    signature: healed_sig,
                    tool_ids,
                    tool_names,
                    visible,
                    context_anchor: row_anchor,
                },
                raw_signature,
            ))
        };

        let matched = if let Some(anchor) = anchor_norm {
            let exact = {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT id, fingerprint, thought, signature, tool_ids, tool_names, visible, COALESCE(context_anchor, 'root')
                         FROM thinking_records
                         WHERE session_key = ?1 AND fingerprint = ?2 AND context_anchor = ?3
                         ORDER BY id DESC LIMIT 1",
                    )
                    .map_err(|e| e.to_string())?;
                let mut rows = stmt
                    .query(params![session_key, fingerprint, anchor])
                    .map_err(|e| e.to_string())?;
                if let Some(row) = rows.next().map_err(|e| e.to_string())? {
                    Some(decode_row(row)?)
                } else {
                    None
                }
            };
            if exact.is_some() {
                exact
            } else {
                // 仅回退匹配未绑定因果锚点（旧版或 root）的记录，绝不跨轮借用绑定了其他因果锚点的记录
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT id, fingerprint, thought, signature, tool_ids, tool_names, visible, COALESCE(context_anchor, 'root')
                         FROM thinking_records
                         WHERE session_key = ?1 AND fingerprint = ?2
                           AND (context_anchor IS NULL OR context_anchor = '' OR context_anchor = 'root')
                         ORDER BY id DESC LIMIT 1",
                    )
                    .map_err(|e| e.to_string())?;
                let mut rows = stmt
                    .query(params![session_key, fingerprint])
                    .map_err(|e| e.to_string())?;
                if let Some(row) = rows.next().map_err(|e| e.to_string())? {
                    Some(decode_row(row)?)
                } else {
                    None
                }
            }
        } else {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, fingerprint, thought, signature, tool_ids, tool_names, visible, COALESCE(context_anchor, 'root')
                     FROM thinking_records
                     WHERE session_key = ?1 AND fingerprint = ?2
                     ORDER BY id DESC LIMIT 1",
                )
                .map_err(|e| e.to_string())?;
            let mut rows = stmt
                .query(params![session_key, fingerprint])
                .map_err(|e| e.to_string())?;
            if let Some(row) = rows.next().map_err(|e| e.to_string())? {
                Some(decode_row(row)?)
            } else {
                None
            }
        };

        if let Some((rec_id, rec, raw_signature)) = matched {
            if let Some(ref h_sig) = rec.signature {
                if raw_signature.as_ref() != Some(h_sig) {
                    enqueue_thinking_heal_signature(db_path, rec_id, h_sig);
                }
            }
            Ok(Some(rec))
        } else {
            Ok(None)
        }
    })
}

pub fn touch_thinking_session(session_key: &str) -> Result<usize, String> {
    if session_key.is_empty() {
        return Ok(0);
    }
    let conn = thinking_db()?;
    touch_thinking_session_on_conn(&conn, session_key)
}

fn touch_thinking_session_on_conn(conn: &Connection, session_key: &str) -> Result<usize, String> {
    let now = chrono::Utc::now().timestamp_millis();
    // Touch a 1-row session table. Never UPDATE thinking_records here — that
    // rewrites every thought/visible TEXT blob for the session.
    conn.execute(
        "INSERT INTO thinking_sessions (session_key, last_accessed) VALUES (?1, ?2)
         ON CONFLICT(session_key) DO UPDATE SET last_accessed = excluded.last_accessed",
        params![session_key, now],
    )
    .map_err(|e| e.to_string())
}

pub fn delete_thinking_records_except_fingerprints(
    session_key: &str,
    keep_fps: &[String],
) -> Result<usize, String> {
    if session_key.is_empty() || keep_fps.is_empty() {
        return Ok(0);
    }
    let conn = thinking_db()?;
    let fps_json = serde_json::to_string(keep_fps).unwrap_or_else(|_| "[]".to_string());
    conn.execute(
        "DELETE FROM thinking_records
         WHERE session_key = ?1
         AND fingerprint NOT IN (SELECT value FROM json_each(?2))",
        params![session_key, fps_json],
    )
    .map_err(|e| e.to_string())
}

pub fn delete_tool_signatures_for_session(session_key: &str) -> Result<usize, String> {
    let clean_key = session_key.trim();
    if clean_key.is_empty() {
        return Ok(0);
    }
    let p1 = format!("{clean_key}\u{1f}%");
    let p2 = format!("%:{clean_key}\u{1f}%");
    with_tool_signature_write_db(|state| {
        let _ = crate::proxy::SignatureCache::bump_session_persist_floor(clean_key);
        let deleted = {
            let mut stmt = state
                .conn
                .prepare_cached(
                    "DELETE FROM tool_signatures WHERE tool_id LIKE ?1 OR tool_id LIKE ?2",
                )
                .map_err(|e| e.to_string())?;
            stmt.execute(params![p1, p2]).map_err(|e| e.to_string())?
        };
        if deleted > 0 {
            bump_tool_sig_global_epoch();
        }
        Ok(deleted)
    })
}

pub fn clear_tool_signatures() -> Result<usize, String> {
    with_tool_signature_write_db(|state| {
        let _ = crate::proxy::SignatureCache::bump_global_persist_floor();
        let deleted = state
            .conn
            .execute("DELETE FROM tool_signatures", [])
            .map_err(|e| e.to_string())?;
        state.writes_since_prune = 0;
        bump_tool_sig_global_epoch();
        Ok(deleted)
    })
}

pub fn delete_thinking_records_for_session(session_key: &str) -> Result<usize, String> {
    let clean = session_key.trim();
    if clean.is_empty() {
        return Ok(0);
    }
    let conn = thinking_db()?;
    let suffix = format!("%:{}", clean);
    let _ = conn.execute(
        "DELETE FROM thinking_sessions WHERE session_key = ?1 OR session_key LIKE ?2",
        params![clean, suffix],
    );
    conn.execute(
        "DELETE FROM thinking_records WHERE session_key = ?1 OR session_key LIKE ?2",
        params![clean, suffix],
    )
    .map_err(|e| e.to_string())
}

/// 精准净化思考记录表中的非法异构签名（保留思考文本与其它健康签名）
pub fn purge_foreign_signatures_for_session_with_model(
    session_key: &str,
    target_model: &str,
) -> Result<usize, String> {
    let is_gemini = target_model.to_lowercase().contains("gemini");
    let is_claude = target_model.to_lowercase().contains("claude");
    if (!is_gemini && !is_claude) || session_key.is_empty() {
        return Ok(0);
    }

    let conn = thinking_db()?;
    let mut stmt = conn
        .prepare_cached("SELECT id, signature FROM thinking_records WHERE session_key = ?1 AND signature IS NOT NULL")
        .map_err(|e| e.to_string())?;

    let rows = stmt
        .query_map(params![session_key], |row| {
            let id: i64 = row.get(0)?;
            let sig: String = row.get(1)?;
            Ok((id, sig))
        })
        .map_err(|e| e.to_string())?;

    let mut ids_to_null = Vec::new();
    for row in rows.flatten() {
        let (id, sig) = row;
        let is_foreign = if is_gemini {
            !crate::proxy::thinking_store::is_likely_gemini_signature(&sig)
        } else if is_claude {
            !crate::proxy::thinking_store::is_claude_signature(&sig)
        } else {
            false
        };
        if is_foreign {
            ids_to_null.push(id);
        }
    }

    let mut total_updated = 0;
    if !ids_to_null.is_empty() {
        let mut update_stmt = conn
            .prepare_cached("UPDATE thinking_records SET signature = NULL WHERE id = ?1")
            .map_err(|e| e.to_string())?;
        for id in ids_to_null {
            if let Ok(n) = update_stmt.execute(params![id]) {
                total_updated += n;
            }
        }
    }

    Ok(total_updated)
}

/// 兼容旧接口：默认按 Gemini 清洗
pub fn purge_foreign_signatures_for_session(session_key: &str) -> Result<usize, String> {
    purge_foreign_signatures_for_session_with_model(session_key, "gemini")
}

/// [Signature-Retry] 让一个会话的全部签名失效（保留思考文本），用于上游 400 签名错误后的重试。
pub fn clear_thinking_signatures_for_session(session_key: &str) -> Result<usize, String> {
    if session_key.is_empty() {
        return Ok(0);
    }
    let conn = thinking_db()?;
    let updated = conn
        .execute(
            "UPDATE thinking_records SET signature = NULL WHERE session_key = ?1 AND signature IS NOT NULL",
            params![session_key],
        )
        .map_err(|e| e.to_string())?;
    Ok(updated)
}

/// 全量清空思考块数据库 (仅清空 thinking_records / thinking_sessions / tool_signatures，绝不触碰 request_logs 日志)
pub fn clear_all_thinking_data() -> Result<usize, String> {
    let mut total_deleted = 0;
    // 先提升清空世代号：任何在清空前捕获 epoch 的并发异步写入都将自动跳过，防止跨线程复活
    THINKING_CLEAR_EPOCH.fetch_add(1, Ordering::AcqRel);
    // 1. 清空 thinking_store.db 中的记录与会话
    let conn = thinking_db()?;
    // 在持有 THINKING_DB 写锁后再次提升世代号，与后台 writer 的持锁双检形成严格串行边界
    THINKING_CLEAR_EPOCH.fetch_add(1, Ordering::AcqRel);
    let deleted = conn
        .execute("DELETE FROM thinking_records", [])
        .map_err(|e| e.to_string())?;
    total_deleted += deleted;
    let _ = conn.execute("DELETE FROM thinking_sessions", []);
    let _ = conn.execute("VACUUM", []);

    // 2. 清空 proxy_logs.db 中残留的历史工具签名表与陈旧思考表 (绝不触碰 request_logs)
    // 与后台批量写线程复用同一写连接锁，并在锁内提升全局持久化代际水位，保证单调防复活
    let _ = with_tool_signature_write_db(|state| {
        let _ = crate::proxy::SignatureCache::bump_global_persist_floor();
        let _ = state.conn.execute("DELETE FROM tool_signatures", []);
        let _ = state.conn.execute("DELETE FROM thinking_records", []);
        let _ = state.conn.execute("DELETE FROM thinking_sessions", []);
        state.writes_since_prune = 0;
        bump_tool_sig_global_epoch();
        Ok(())
    });

    Ok(total_deleted)
}

pub fn get_thinking_records_count() -> Result<usize, String> {
    let conn = thinking_db()?;
    let count: usize = conn
        .query_row("SELECT COUNT(*) FROM thinking_records", [], |row| {
            row.get(0)
        })
        .unwrap_or(0);
    Ok(count)
}

pub fn cleanup_old_thinking_records(days: i64) -> Result<usize, String> {
    let cutoff = chrono::Utc::now().timestamp_millis() - (days * 24 * 3600 * 1000);
    let deleted_tools = connect_db()
        .ok()
        .and_then(|conn| prune_tool_signatures(&conn, MAX_TOOL_SIGNATURES_ROWS, days).ok())
        .unwrap_or(0);
    let conn = thinking_db()?;
    let deleted_records = conn
        .execute(
            "DELETE FROM thinking_records WHERE session_key IN (
                SELECT session_key FROM thinking_sessions WHERE last_accessed < ?1
             ) OR (
                session_key NOT IN (SELECT session_key FROM thinking_sessions)
                AND COALESCE(last_accessed, created_at) < ?1
             )",
            params![cutoff],
        )
        .unwrap_or(0);
    let _ = conn.execute(
        "DELETE FROM thinking_sessions WHERE last_accessed < ?1",
        params![cutoff],
    );
    Ok(deleted_tools + deleted_records)
}

pub fn apply_retention(policy: &LogRetentionConfig) -> Result<(usize, usize), String> {
    let _guard = LOG_WRITE_LOCK.lock().map_err(|e| e.to_string())?;
    let conn = connect_db()?;
    apply_retention_with_connection(&conn, policy)
}

fn apply_retention_with_connection(
    conn: &Connection,
    policy: &LogRetentionConfig,
) -> Result<(usize, usize), String> {
    // 请求体不再按时间强制清空，完全由容量上限与行数滑动窗口整体托管，保留完整报文
    let bodies_cleared = 0;

    // 注意：已移除基于 max_age_days 的按天整行删除逻辑，改为条数上限与空间上限滑动窗口淘汰
    let mut rows_deleted = 0;
    if policy.max_rows > 0 {
        // idx_timestamp covers rowid: only visit payload rows that actually expire.
        rows_deleted += conn.execute(
            "DELETE FROM request_logs WHERE rowid IN (SELECT rowid FROM request_logs ORDER BY timestamp DESC LIMIT -1 OFFSET ?1)",
            [policy.max_rows],
        ).map_err(|e| e.to_string())?;
    }

    // 按空间上限执行 30% 滑动窗口尾部淘汰
    let budget = policy.budget_bytes();
    if budget > 0 && disk_bytes(conn).unwrap_or(0) > budget {
        let (evicted, _) = evict_sliding_window(conn, budget)?;
        rows_deleted += evicted;
    }

    // An idle maintenance tick must not rebuild a packed legacy database or
    // truncate a reusable WAL. Keep reclaiming pending free pages on later ticks.
    if rows_deleted > 0
        || conn
            .pragma_query_value::<u64, _>(None, "freelist_count", |r| r.get(0))
            .unwrap_or(1)
            > 0
        || (budget > 0 && disk_bytes(conn).unwrap_or(budget) >= budget)
    {
        reclaim_space(conn)?;
    }
    Ok((bodies_cleared, rows_deleted))
}

fn reclaim_space(conn: &Connection) -> Result<(), String> {
    let checkpoint = || -> Result<(), String> {
        let busy: i64 = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        if busy != 0 {
            tracing::warn!("proxy log checkpoint busy");
        }
        Ok(())
    };
    checkpoint()?;

    let auto_vacuum: i64 = conn
        .pragma_query_value(None, "auto_vacuum", |r| r.get(0))
        .unwrap_or(0);

    if auto_vacuum == 2 {
        // Draining all free pages incrementally in batches
        for _ in 0..50 {
            let free: u64 = conn
                .pragma_query_value(None, "freelist_count", |r| r.get(0))
                .unwrap_or(0);
            if free == 0 {
                break;
            }
            let step = free.min(1000);
            let mut vacuum = conn
                .prepare(&format!("PRAGMA incremental_vacuum({})", step))
                .map_err(|e| e.to_string())?;
            let mut pages = vacuum.query([]).map_err(|e| e.to_string())?;
            while pages.next().map_err(|e| e.to_string())?.is_some() {}
            drop(pages);
        }
    } else {
        // Non-incremental or legacy database: full VACUUM to shrink disk size
        let _ = conn.execute("VACUUM", []);
    }

    checkpoint()
}

fn disk_bytes(conn: &Connection) -> Result<u64, String> {
    let path = conn.path().ok_or("proxy log database has no file path")?;
    [PathBuf::from(path), PathBuf::from(format!("{path}-wal"))]
        .iter()
        .try_fold(0u64, |total, path| match std::fs::metadata(path) {
            Ok(metadata) => Ok(total.saturating_add(metadata.len())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(total),
            Err(e) => Err(e.to_string()),
        })
}

pub fn get_proxy_db_disk_bytes() -> Result<u64, String> {
    let conn = connect_db()?;
    disk_bytes(&conn)
}

/// 滑动窗口尾部淘汰机制：
/// 当日志数据库达到或即将超过预算上限时，自动清理最尾部（最早）的日志，
/// 一次性挤出最大存储空间的 30%（即让体积回落到 <= 70% 预算内），
/// 并记录日志，随后返回清理的记录数与释放字节数。
pub fn evict_sliding_window(conn: &Connection, budget: u64) -> Result<(usize, u64), String> {
    if budget == 0 {
        return Ok((0, 0));
    }
    let before_bytes = disk_bytes(conn)?;
    // 一次挤出最大空间的 30% (即目标保留 <= 70% 的最大上限)
    let evict_quota = (budget as f64 * 0.30) as u64;
    let target_bytes = budget.saturating_sub(evict_quota);

    if before_bytes <= target_bytes {
        return Ok((0, 0));
    }

    let mut total_deleted: usize = 0;
    // 循环按批次从最尾部（最早记录，timestamp ASC）清理
    for _ in 0..100 {
        let deleted = conn
            .execute(
                "DELETE FROM request_logs WHERE id IN (
                SELECT id FROM request_logs ORDER BY timestamp ASC LIMIT 250
            )",
                [],
            )
            .map_err(|e| e.to_string())?;

        if deleted == 0 {
            break;
        }
        total_deleted += deleted;
        reclaim_space(conn)?;

        let current_bytes = disk_bytes(conn)?;
        if current_bytes <= target_bytes {
            break;
        }
    }

    let after_bytes = disk_bytes(conn)?;
    let freed_bytes = before_bytes.saturating_sub(after_bytes);

    if total_deleted > 0 {
        tracing::info!(
            "[ProxyLog Sliding Window] Disk budget reached ({:.2} GB limit). Evicted {} tail records, freed {:.2} MB (target 30% quota: {:.2} MB). Current size: {:.2} MB.",
            budget as f64 / 1_073_741_824.0,
            total_deleted,
            freed_bytes as f64 / 1_048_576.0,
            evict_quota as f64 / 1_048_576.0,
            after_bytes as f64 / 1_048_576.0
        );
    }

    Ok((total_deleted, freed_bytes))
}

fn projected_bytes(conn: &Connection, log_bytes: u64) -> Result<u64, String> {
    let free: u64 = conn
        .pragma_query_value(None, "freelist_count", |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let page_size: u64 = conn
        .pragma_query_value(None, "page_size", |r| r.get(0))
        .map_err(|e| e.to_string())?;
    // Free pages avoid database growth, but still need WAL frames during the transaction.
    Ok(disk_bytes(conn)?
        .saturating_add(log_bytes.saturating_mul(2))
        .saturating_add(log_bytes.saturating_sub(free.saturating_mul(page_size)))
        .saturating_add(64 * 1024))
}

fn make_room(conn: &Connection, budget: u64, log_bytes: u64) -> Result<(), String> {
    if budget == 0 {
        return Err("proxy log disk budget is 0".to_string());
    }
    if projected_bytes(conn, log_bytes)? <= budget {
        return Ok(());
    }
    reclaim_space(conn)?;
    if projected_bytes(conn, log_bytes)? <= budget {
        return Ok(());
    }

    let auto_vacuum: i64 = conn
        .pragma_query_value(None, "auto_vacuum", |r| r.get(0))
        .unwrap_or(0);
    // Legacy files cannot shrink: even reusing all free pages still needs WAL headroom.
    if auto_vacuum == 0
        && disk_bytes(conn)?
            .saturating_add(log_bytes.saturating_mul(2))
            .saturating_add(64 * 1024)
            > budget
    {
        return Err("legacy proxy log database cannot shrink within budget".to_string());
    }

    // 优先触发 30% 滑动窗口机制清理最尾部历史日志
    let (evicted, _) = evict_sliding_window(conn, budget)?;
    if evicted > 0 {
        reclaim_space(conn)?;
    }

    if projected_bytes(conn, log_bytes)? <= budget {
        return Ok(());
    }

    let target = budget.saturating_mul(7) / 10;
    // Bounded work per write, oldest bodies first, then oldest summaries. No full-body reads.
    for _ in 0..8 {
        let before = projected_bytes(conn, log_bytes)?;
        let cleared = conn.execute(
            "UPDATE request_logs SET request_body = NULL, upstream_request_body = NULL, response_body = NULL,
             request_headers = NULL, upstream_request_headers = NULL, response_headers = NULL WHERE id IN
             (SELECT id FROM request_logs WHERE request_body IS NOT NULL OR upstream_request_body IS NOT NULL OR response_body IS NOT NULL ORDER BY timestamp ASC LIMIT 64)", []
        ).map_err(|e| e.to_string())?;
        if cleared == 0 {
            conn.execute("DELETE FROM request_logs WHERE id IN (SELECT id FROM request_logs ORDER BY timestamp ASC LIMIT 64)", [])
                .map_err(|e| e.to_string())?;
        }
        reclaim_space(conn)?;
        let after = projected_bytes(conn, log_bytes)?;
        if after <= target {
            return Ok(());
        }
        if after >= before {
            break;
        }
    }
    if projected_bytes(conn, log_bytes)? <= budget {
        Ok(())
    } else {
        // [FIX] 防范非日志表 (如 tool_signatures) 导致的磁盘配额死锁：
        // 若已执行多轮清理但物理文件依然超预算，且 request_logs 表已删空或仅存微量记录，
        // 绝不可直接抛错导致全代理请求日志无法持久化并彻底致盲监控。
        let remaining_logs: i64 = conn
            .query_row("SELECT COUNT(*) FROM request_logs", [], |r| r.get(0))
            .unwrap_or(0);
        if remaining_logs <= 1 {
            // [Defect 12] 尝试主动修剪 tool_signatures 表以释放空间
            let _ = prune_tool_signatures(conn, MAX_TOOL_SIGNATURES_ROWS / 2, 3);
            let _ = reclaim_space(conn);
            if projected_bytes(conn, log_bytes)? <= budget {
                return Ok(());
            }
            tracing::warn!(
                "[ProxyLog] Disk budget reached ({:.2} MB) but database size is occupied by non-log tables. Preserving service logging availability.",
                budget as f64 / 1_048_576.0
            );
            Ok(())
        } else {
            Err("proxy log disk budget exhausted".to_string())
        }
    }
}

pub fn save_log(log: ProxyRequestLog) -> Result<(), String> {
    save_log_mode(
        log,
        std::env::var("ABV_LOG_BODY_COMPRESSION").as_deref() == Ok("1"),
    )
}
fn save_log_mode(mut log: ProxyRequestLog, compress: bool) -> Result<(), String> {
    let bodies = [
        log.request_body.take(),
        log.upstream_request_body.take(),
        log.response_body.take(),
    ]
    .map(|v| encode_body(v, compress));
    // 在获取 LOG_WRITE_LOCK 之前读取内存热配置快照，消除临界区内同步读盘及 LOG_WRITE_LOCK -> CONFIG_WRITE_LOCK 嵌套风险
    let policy = crate::modules::config::get_hot_runtime_config().log_retention;
    let _guard = LOG_WRITE_LOCK.lock().map_err(|e| e.to_string())?;
    let db_path = get_proxy_db_path()?;
    let slot = PROXY_LOG_WRITE_DB.get_or_init(|| Mutex::new(None));
    let mut pooled = slot.lock().map_err(|e| e.to_string())?;
    let need_open = match pooled.as_ref() {
        Some(existing) => existing.path != db_path,
        None => true,
    };
    if need_open {
        let conn = Connection::open(&db_path).map_err(|e| e.to_string())?;
        apply_log_pragmas(&conn)?;
        *pooled = Some(ProxyLogWriteDb {
            path: db_path,
            conn,
            writes_since_shrink: 0,
        });
    }

    let writer = pooled
        .as_mut()
        .ok_or_else(|| "proxy log write connection unavailable".to_string())?;
    let res = insert_log(&writer.conn, log, &policy, bodies);
    if res.is_ok() {
        writer.writes_since_shrink += 1;
        if writer.writes_since_shrink >= PROXY_LOG_SHRINK_WRITE_INTERVAL {
            writer.writes_since_shrink = 0;
            let _ = writer.conn.execute_batch("PRAGMA shrink_memory;");
        }
    } else {
        // Drop potentially broken/stale handle so next write opens cleanly.
        *pooled = None;
    }
    res
}

#[cfg(test)]
fn save_log_with_connection(
    conn: &Connection,
    mut log: ProxyRequestLog,
    policy: &LogRetentionConfig,
) -> Result<(), String> {
    let bodies = [
        log.request_body.take(),
        log.upstream_request_body.take(),
        log.response_body.take(),
    ]
    .map(|v| encode_body(v, false));
    insert_log(conn, log, policy, bodies)
}
fn insert_log(
    conn: &Connection,
    mut log: ProxyRequestLog,
    policy: &LogRetentionConfig,
    mut bodies: [rusqlite::types::Value; 3],
) -> Result<(), String> {
    conn.busy_timeout(std::time::Duration::from_millis(250))
        .map_err(|e| e.to_string())?;
    log.error = log
        .error
        .as_ref()
        .map(|error| error.chars().take(1024).collect());
    let budget = policy.budget_bytes();
    let summary_bytes = [&log.id, &log.method, &log.url]
        .iter()
        .map(|s| s.len() as u64)
        .sum::<u64>()
        + [
            &log.model,
            &log.mapped_model,
            &log.upstream_model,
            &log.account_email,
            &log.client_ip,
            &log.error,
            &log.protocol,
            &log.username,
        ]
        .iter()
        .filter_map(|s| s.as_ref())
        .map(|s| s.len() as u64)
        .sum::<u64>()
        + 1024;
    let body_bytes = [
        &log.request_headers,
        &log.upstream_request_headers,
        &log.response_headers,
    ]
    .iter()
    .filter_map(|s| s.as_ref())
    .map(|s| s.len() as u64)
    .sum::<u64>()
        + bodies
            .iter()
            .map(|v| match v {
                rusqlite::types::Value::Text(x) => x.len() as u64,
                rusqlite::types::Value::Blob(x) => x.len() as u64,
                _ => 0,
            })
            .sum::<u64>();
    let mut log_bytes = summary_bytes.saturating_add(body_bytes);
    if log_bytes.saturating_mul(3).saturating_add(64 * 1024) > budget / 5 * 4 {
        bodies.fill(rusqlite::types::Value::Null);
        log.request_headers = None;
        log.upstream_request_headers = None;
        log.response_headers = None;
        log_bytes = summary_bytes;
    }
    if log_bytes.saturating_mul(3).saturating_add(64 * 1024) > budget {
        return Err("proxy log summary exceeds disk budget".to_string());
    }
    make_room(conn, budget, log_bytes)?;

    conn.execute(
        "INSERT INTO request_logs (id, timestamp, method, url, status, duration, model, error, request_body, upstream_request_body, response_body, input_tokens, output_tokens, cached_tokens, reasoning_tokens, account_email, mapped_model, protocol, client_ip, username, request_headers, upstream_request_headers, response_headers, session_id, upstream_model)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)",
        params![
            log.id,
            log.timestamp,
            log.method,
            log.url,
            log.status,
            log.duration,
            log.model,
            log.error,
            bodies[0],bodies[1],bodies[2],
            log.input_tokens,
            log.output_tokens,
            log.cached_tokens,
            log.reasoning_tokens,
            log.account_email,
            log.mapped_model,
            log.protocol,
            log.client_ip,
            log.username,
            log.request_headers,
            log.upstream_request_headers,
            log.response_headers,
            log.session_id,
            log.upstream_model,
        ],
    ).map_err(|e| e.to_string())?;

    Ok(())
}

/// Get logs summary (without large request_body and response_body fields) with pagination
pub fn get_logs_summary(limit: usize, offset: usize) -> Result<Vec<ProxyRequestLog>, String> {
    let conn = connect_db()?;

    let mut stmt = conn
        .prepare(
            "SELECT id, timestamp, method, url, status, duration, model, substr(error, 1, 1024),
                NULL as request_body, NULL as upstream_request_body, NULL as response_body,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens, account_email, mapped_model, protocol, client_ip, username,
                NULL as request_headers, NULL as upstream_request_headers, response_headers,
                session_id, upstream_model
         FROM request_logs 
         ORDER BY timestamp DESC 
         LIMIT ?1 OFFSET ?2",
        )
        .map_err(|e| e.to_string())?;

    let logs_iter = stmt
        .query_map([limit, offset], map_request_log_row)
        .map_err(|e| e.to_string())?;

    let mut logs = Vec::new();
    for log in logs_iter {
        logs.push(log.map_err(|e| e.to_string())?);
    }
    Ok(logs)
}

/// Get logs (backward compatible, calls get_logs_summary)
pub fn get_logs(limit: usize) -> Result<Vec<ProxyRequestLog>, String> {
    get_logs_summary(limit, 0)
}

pub fn get_stats() -> Result<crate::proxy::monitor::ProxyStats, String> {
    let conn = connect_db()?;

    // Optimized: Use single query instead of three separate queries
    // Use COALESCE to handle NULL values when table is empty (SUM returns NULL for empty set)
    let (total_requests, success_count, error_count): (u64, u64, u64) = conn
        .query_row(
            "SELECT
            COUNT(*) as total,
            COALESCE(SUM(CASE WHEN status = 101 OR (status >= 200 AND status < 400) THEN 1 ELSE 0 END), 0) as success,
            COALESCE(SUM(CASE WHEN status != 101 AND (status < 200 OR status >= 400) THEN 1 ELSE 0 END), 0) as error
         FROM request_logs",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|e| e.to_string())?;

    Ok(crate::proxy::monitor::ProxyStats {
        total_requests,
        success_count,
        error_count,
    })
}

/// Get single log detail (with request_body and response_body)
pub fn get_log_detail(log_id: &str) -> Result<ProxyRequestLog, String> {
    let conn = connect_db()?;

    let mut stmt = conn
        .prepare(
            "SELECT id, timestamp, method, url, status, duration, model, error,
                request_body, upstream_request_body, response_body, input_tokens, output_tokens,
                cached_tokens, reasoning_tokens, account_email, mapped_model, protocol, client_ip, username,
                request_headers, upstream_request_headers, response_headers,
                session_id, upstream_model
         FROM request_logs
         WHERE id = ?1",
        )
        .map_err(|e| e.to_string())?;

    stmt.query_row([log_id], map_request_log_row)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod thinking_pack_tests {
    use super::*;

    #[test]
    fn pack_roundtrip_short_and_long() {
        let short = "hello thought";
        assert_eq!(unpack_thought(&pack_thought(short)), short);
        assert!(pack_thought(short).starts_with(THOUGHT_RAW_MAGIC));

        let long = "word ".repeat(2000);
        let packed = pack_thought(&long);
        assert!(
            packed.starts_with(THOUGHT_GZIP_MAGIC),
            "long thought should gzip"
        );
        assert!(packed.len() < long.len());
        assert_eq!(unpack_thought(&packed), long);
    }

    #[test]
    fn unpack_legacy_utf8() {
        assert_eq!(unpack_thought(b"plain old thought"), "plain old thought");
    }

    #[test]
    fn persist_visible_drops_tool_turns() {
        assert_eq!(
            persist_visible(&["call_1".to_string()], "I will run the tool"),
            ""
        );
        assert_eq!(persist_visible(&[], "hello"), "hello");
    }
}

#[cfg(test)]
mod tool_signature_tests {
    use super::*;
    use crate::proxy::monitor::prompt_log_tests::TestDataDir;

    #[test]
    fn tool_signature_misses_reuse_readonly_connection() {
        let _dir = TestDataDir::new();
        assert!(load_tool_signature("missing").is_err());
        assert!(!get_proxy_db_path().unwrap().exists());
        init_db().unwrap();
        let writer = connect_db().unwrap();
        assert_eq!(
            writer
                .pragma_query_value::<i64, _>(None, "auto_vacuum", |r| r.get(0))
                .unwrap(),
            2
        );
        let before: i64 = writer
            .pragma_query_value(None, "data_version", |r| r.get(0))
            .unwrap();
        assert_eq!(load_tool_signature("missing").unwrap(), None);
        {
            let db = TOOL_SIGNATURE_DB.get().unwrap().lock().unwrap();
            let conn = db.as_ref().unwrap().conns[0].lock().unwrap();
            assert!(conn.is_readonly(rusqlite::DatabaseName::Main).unwrap());
            // A connection-local setting detects accidental reopening on a miss.
            conn.pragma_update(None, "cache_size", -1234).unwrap();
        }
        for _ in 0..32 {
            assert_eq!(load_tool_signature("missing").unwrap(), None);
        }
        {
            let db = TOOL_SIGNATURE_DB.get().unwrap().lock().unwrap();
            let conn = db.as_ref().unwrap().conns[0].lock().unwrap();
            assert_eq!(
                conn.pragma_query_value::<i64, _>(None, "cache_size", |r| r.get(0))
                    .unwrap(),
                -1234
            );
            assert!(conn.is_autocommit());
            assert_eq!(conn.total_changes(), 0);
        }
        let after: i64 = writer
            .pragma_query_value(None, "data_version", |r| r.get(0))
            .unwrap();
        assert_eq!(after, before);
        TOOL_SIGNATURE_DB.get().unwrap().lock().unwrap().take();
    }

    #[test]
    fn tool_signature_reads_follow_writes_and_data_dir_changes() {
        let _dir = TestDataDir::new();
        init_db().unwrap();
        let signature = "s".repeat(60);
        assert_eq!(load_tool_signature("tool").unwrap(), None);
        save_tool_signature("tool", &signature).unwrap();
        assert_eq!(
            load_tool_signature("tool").unwrap(),
            Some(signature.clone())
        );
        let replacement = "r".repeat(60);
        save_tool_signature("tool", &replacement).unwrap();
        assert_eq!(
            load_tool_signature("tool").unwrap(),
            Some(replacement.clone())
        );
        {
            let _other_dir = TestDataDir::new();
            assert!(load_tool_signature("tool").is_err());
            init_db().unwrap();
            assert_eq!(load_tool_signature("tool").unwrap(), None);
            save_tool_signature("tool", &signature).unwrap();
            assert_eq!(load_tool_signature("tool").unwrap(), Some(signature));
            TOOL_SIGNATURE_DB.get().unwrap().lock().unwrap().take();
            if let Some(w) = TOOL_SIGNATURE_WRITE_DB.get() {
                w.lock().unwrap().take();
            }
        }
        assert_eq!(load_tool_signature("tool").unwrap(), Some(replacement));
        TOOL_SIGNATURE_DB.get().unwrap().lock().unwrap().take();
        if let Some(w) = TOOL_SIGNATURE_WRITE_DB.get() {
            w.lock().unwrap().take();
        }
    }

    #[test]
    fn test_tool_signatures_ttl_and_row_bound_pruning() {
        let _dir = TestDataDir::new();
        init_db().unwrap();
        let conn = connect_db().unwrap();

        let now = chrono::Utc::now().timestamp_millis();
        let old_time = now - (10 * 24 * 3600 * 1000); // 10 days ago (expired under 7-day TTL)
        let fresh_time = now - (2 * 24 * 3600 * 1000); // 2 days ago (valid)

        // Insert 3 expired signatures and 2 fresh signatures
        for i in 1..=3 {
            conn.execute(
                "INSERT INTO tool_signatures (tool_id, signature, created_at) VALUES (?1, ?2, ?3)",
                params![format!("old_tool_{}", i), "sig_old", old_time + i],
            )
            .unwrap();
        }
        for i in 1..=2 {
            conn.execute(
                "INSERT INTO tool_signatures (tool_id, signature, created_at) VALUES (?1, ?2, ?3)",
                params![format!("fresh_tool_{}", i), "sig_fresh", fresh_time + i],
            )
            .unwrap();
        }

        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM tool_signatures", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total, 5);

        // 1. Test TTL pruning (7 days)
        let deleted = prune_tool_signatures(&conn, 100, 7).unwrap();
        assert_eq!(deleted, 3);
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM tool_signatures", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining, 2);

        // 2. Test row bounding (max_rows)
        // Insert 10 additional signatures with ascending timestamps
        for i in 1..=10 {
            conn.execute(
                "INSERT INTO tool_signatures (tool_id, signature, created_at) VALUES (?1, ?2, ?3)",
                params![format!("bounded_tool_{}", i), "sig", now + i],
            )
            .unwrap();
        }
        // Total rows: 2 + 10 = 12
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM tool_signatures", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total, 12);

        // Bound to 5 rows (excess 7 rows should be pruned, keeping the 5 newest)
        let deleted = prune_tool_signatures(&conn, 5, 0).unwrap();
        assert_eq!(deleted, 7);

        let final_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM tool_signatures", [], |r| r.get(0))
            .unwrap();
        assert_eq!(final_count, 5);

        // The remaining 5 tools should be the latest bounded_tool_6 through 10
        let newest_exists: bool = conn
            .query_row(
                "SELECT COUNT(*) FROM tool_signatures WHERE tool_id = 'bounded_tool_10'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            == 1;
        assert!(newest_exists);

        let oldest_pruned: bool = conn
            .query_row(
                "SELECT COUNT(*) FROM tool_signatures WHERE tool_id = 'fresh_tool_1'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            == 0;
        assert!(oldest_pruned);
    }

    #[test]
    fn test_save_tool_signature_prunes_expired_signatures() {
        let _dir = TestDataDir::new();
        init_db().unwrap();
        let conn = connect_db().unwrap();

        let now = chrono::Utc::now().timestamp_millis();
        let expired = now - (15 * 24 * 3600 * 1000); // 15 days ago

        // Insert an expired signature directly into the DB
        conn.execute(
            "INSERT INTO tool_signatures (tool_id, signature, created_at) VALUES (?1, ?2, ?3)",
            params![
                "expired_tool",
                "valid_base64_signature_here_which_is_long_enough",
                expired
            ],
        )
        .unwrap();

        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM tool_signatures", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);

        // Reaching the amortized write threshold triggers pruning of expired entries
        let sig = "s".repeat(60);
        for i in 1..TOOL_SIG_PRUNE_WRITE_INTERVAL {
            save_tool_signature(&format!("warmup_tool_{i}"), &sig).unwrap();
        }
        save_tool_signature("new_tool", &sig).unwrap();

        // Expired signature must have been pruned, while fresh entries remain
        let expired_found = load_tool_signature("expired_tool").unwrap();
        assert_eq!(expired_found, None);

        let new_found = load_tool_signature("new_tool").unwrap();
        assert_eq!(new_found, Some(sig));
        if let Some(r) = TOOL_SIGNATURE_DB.get() {
            r.lock().unwrap().take();
        }
        if let Some(w) = TOOL_SIGNATURE_WRITE_DB.get() {
            w.lock().unwrap().take();
        }
    }

    #[test]
    fn test_save_tool_signature_reuses_write_connection_and_throttles_pruning() {
        let _dir = TestDataDir::new();
        init_db().unwrap();
        let sig = "s".repeat(60);

        // 1. First write initializes persistent write connection without synchronous full-table prune
        save_tool_signature("tool_init", &sig).unwrap();
        let (writes_after_init, last_prune_after_init) = {
            let guard = TOOL_SIGNATURE_WRITE_DB
                .get()
                .unwrap()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let state = guard.as_ref().unwrap();
            // Sentinel connection-local pragma detects accidental connection reopening
            state.conn.pragma_update(None, "cache_size", -2345).unwrap();
            (state.writes_since_prune, state.last_prune_ms)
        };
        assert_eq!(writes_after_init, 1);
        assert!(last_prune_after_init > 0);

        // 2. Insert an expired row out-of-band; subsequent writes below threshold must NOT scan/prune
        let inspect_conn = connect_db().unwrap();
        let expired = chrono::Utc::now().timestamp_millis() - (15 * 24 * 3600 * 1000);
        inspect_conn
            .execute(
                "INSERT INTO tool_signatures (tool_id, signature, created_at) VALUES (?1, ?2, ?3)",
                params!["out_of_band_expired", &sig, expired],
            )
            .unwrap();

        for i in 2..TOOL_SIG_PRUNE_WRITE_INTERVAL {
            save_tool_signature(&format!("tool_fast_{i}"), &sig).unwrap();
        }

        // Write connection was reused (sentinel cache_size preserved) and prune was throttled
        let (reused_cache_size, writes_before_threshold) = {
            let guard = TOOL_SIGNATURE_WRITE_DB
                .get()
                .unwrap()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let state = guard.as_ref().unwrap();
            let cs = state
                .conn
                .pragma_query_value::<i64, _>(None, "cache_size", |r| r.get(0))
                .unwrap();
            (cs, state.writes_since_prune)
        };
        assert_eq!(reused_cache_size, -2345);
        assert_eq!(writes_before_threshold, TOOL_SIG_PRUNE_WRITE_INTERVAL - 1);
        let still_present: i64 = inspect_conn
            .query_row(
                "SELECT COUNT(*) FROM tool_signatures WHERE tool_id = 'out_of_band_expired'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(still_present, 1);

        // 3. Hitting TOOL_SIG_PRUNE_WRITE_INTERVAL triggers amortized prune automatically
        save_tool_signature("tool_trigger_prune", &sig).unwrap();
        let after_prune: i64 = inspect_conn
            .query_row(
                "SELECT COUNT(*) FROM tool_signatures WHERE tool_id = 'out_of_band_expired'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(after_prune, 0);

        if let Some(r) = TOOL_SIGNATURE_DB.get() {
            r.lock().unwrap().take();
        }
        if let Some(w) = TOOL_SIGNATURE_WRITE_DB.get() {
            w.lock().unwrap().take();
        }
    }

    #[test]
    fn test_save_tool_signatures_batch_persists_atomically() {
        let _dir = TestDataDir::new();
        init_db().unwrap();
        let (_, key0_epoch_before) = current_tool_sig_epochs("sess\u{1f}call_0");
        let (_, untouched_epoch_before) = current_tool_sig_epochs("sess\u{1f}untouched");
        let sig = "b".repeat(60);

        let batch: Vec<(String, String)> = (0..50)
            .map(|i| (format!("sess\u{1f}call_{i}"), sig.clone()))
            .collect();
        let written = save_tool_signatures_batch(&batch).unwrap();
        assert_eq!(written, 50);
        let (_, key0_epoch_after) = current_tool_sig_epochs("sess\u{1f}call_0");
        let (_, untouched_epoch_after) = current_tool_sig_epochs("sess\u{1f}untouched");
        assert!(key0_epoch_after > key0_epoch_before);
        assert_eq!(untouched_epoch_after, untouched_epoch_before);

        assert_eq!(
            load_tool_signature("sess\u{1f}call_0").unwrap(),
            Some(sig.clone())
        );
        assert_eq!(load_tool_signature("sess\u{1f}call_49").unwrap(), Some(sig));

        if let Some(r) = TOOL_SIGNATURE_DB.get() {
            r.lock().unwrap().take();
        }
        if let Some(w) = TOOL_SIGNATURE_WRITE_DB.get() {
            w.lock().unwrap().take();
        }
    }
}

#[cfg(test)]
mod thinking_sqlite_tests {
    use super::*;
    use crate::proxy::monitor::prompt_log_tests::TestDataDir;

    #[test]
    fn test_thinking_record_deduplication_and_penetration_lookup() {
        let _dir = TestDataDir::new();

        let session_key = "test_tenant:sess-123456";
        let tool_id = "call_abc999";
        let real_sig = "s".repeat(60);

        // 1. 首次写入：实质思考 + tool_id
        save_thinking_record(
            session_key,
            "fp_turn1",
            "This is deep analytical thinking about rust code",
            Some(&real_sig),
            &[tool_id.to_string()],
            &[],
            "visible",
        )
        .unwrap();

        // 2. 二次写入相同 tool_id（例如客户端再次回传包含占位符的相同轮次）：绝不叠加新行，绝不将实质思考覆盖为占位符！
        save_thinking_record(
            session_key,
            "fp_turn1",
            "...",
            Some(&real_sig),
            &[tool_id.to_string()],
            &[],
            "visible",
        )
        .unwrap();

        // 3. 验证 SQLite 中仅存 1 行，且保留高质量思考
        let all = load_thinking_records(session_key).unwrap();
        assert_eq!(all.len(), 1, "Duplicate tool saves must be deduplicated!");
        assert_eq!(
            all[0].thought,
            "This is deep analytical thinking about rust code"
        );
        assert_eq!(all[0].signature, Some(real_sig.clone()));

        // 4. 精准穿透点查 tool_id
        let loaded = load_thinking_by_tool_id(session_key, tool_id).unwrap();
        assert!(loaded.is_some());
        let rec = loaded.unwrap();
        assert_eq!(
            rec.thought,
            "This is deep analytical thinking about rust code"
        );
        assert_eq!(rec.signature, Some(real_sig));

        // 5. 不存在的 tool_id 应当正确返回 None
        let missing = load_thinking_by_tool_id(session_key, "call_nonexistent").unwrap();
        assert!(missing.is_none());

        // 6. 纯文本指纹点查测试
        let text_fp = "fp_pure_text_1";
        save_thinking_record(
            session_key,
            text_fp,
            "Pure text reasoning",
            None,
            &[],
            &[],
            "pure text visible",
        )
        .unwrap();
        let loaded_text = load_thinking_by_fingerprint(session_key, text_fp).unwrap();
        assert!(loaded_text.is_some());
        assert_eq!(loaded_text.unwrap().thought, "Pure text reasoning");
    }

    #[test]
    fn test_signature_healing_and_write_back() {
        use base64::Engine;
        let _dir = TestDataDir::new();
        init_db().unwrap();

        let session_key = "test_tenant:sess-healing";
        let tool_id = "call_corrupted_1";

        // 构造一个典型的被错误解码为 UTF-8 原始 Protobuf 二进制的签名 (首字节 0x12)
        let raw_proto_bytes = [
            0x12, 0x26, 0x0a, 0x24, b'e', b'2', b'4', b'8', b'3', b'0', b'a', b'7', b'-', b'5',
            b'c', b'd', b'6', b'-', b'4', b'2', b'f', b'e', b'-', b'9', b'9', b'8', b'b', b'-',
            b'e', b'e', b'5', b'3', b'9', b'e', b'7', b'2', b'b', b'9', b'c', b'3',
        ];
        let raw_corrupted_sig = String::from_utf8(raw_proto_bytes.to_vec()).unwrap();
        let expected_base64 = base64::engine::general_purpose::STANDARD.encode(raw_proto_bytes);
        assert_eq!(
            expected_base64,
            "EiYKJGUyNDgzMGE3LTVjZDYtNDJmZS05OThiLWVlNTM5ZTcyYjljMw=="
        );

        // 1. normalize_and_heal_signature 单测
        assert_eq!(
            normalize_and_heal_signature(&raw_corrupted_sig),
            Some(expected_base64.clone())
        );
        assert_eq!(
            normalize_and_heal_signature(&expected_base64),
            Some(expected_base64.clone())
        );
        assert_eq!(normalize_and_heal_signature(SENTINEL_SIGNATURE), None);
        assert_eq!(normalize_and_heal_signature("short"), None);

        // 2. save_tool_signature 会自动自愈为 Base64 存储
        save_tool_signature(tool_id, &raw_corrupted_sig).unwrap();
        let loaded_tool_sig = load_tool_signature(tool_id).unwrap();
        assert_eq!(loaded_tool_sig, Some(expected_base64.clone()));

        // 3. 模拟底层 SQLite 已经脏存了原始二进制签名的历史数据
        let conn = connect_db().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO tool_signatures (tool_id, signature, created_at) VALUES (?1, ?2, ?3)",
            params!["call_legacy_dirty", &raw_corrupted_sig, 1000],
        ).unwrap();
        drop(conn);

        // load_tool_signature 读出时自动识别并修复，且反向写回 SQLite
        let loaded_dirty = load_tool_signature("call_legacy_dirty").unwrap();
        assert_eq!(loaded_dirty, Some(expected_base64.clone()));

        // 验证 SQLite 中确实已被写回替换为标准 Base64 格式
        let conn = connect_db().unwrap();
        let in_db: String = conn
            .query_row(
                "SELECT signature FROM tool_signatures WHERE tool_id = 'call_legacy_dirty'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(in_db, expected_base64);

        // 4. thinking_records 自愈与反向写回测试
        let think_conn = thinking_db().unwrap();
        think_conn.execute(
            "INSERT INTO thinking_records (session_key, fingerprint, thought, signature, tool_ids, tool_names, visible, created_at, primary_tool_id, causal_tool_id)
             VALUES (?1, 'fp_dirty', ?2, ?3, '[\"call_corrupted_1\"]', '[]', 'vis', 1000, 'call_corrupted_1', 'call_corrupted_1')",
            params![session_key, pack_thought("thinking content"), &raw_corrupted_sig],
        ).unwrap();
        drop(think_conn);

        // load_thinking_by_tool_id 点查时触发反向自愈写回
        let loaded_rec = load_thinking_by_tool_id(session_key, "call_corrupted_1")
            .unwrap()
            .unwrap();
        assert_eq!(loaded_rec.signature, Some(expected_base64.clone()));

        // 验证 thinking_records 表中 signature 字段已被更新为自愈后的 Base64
        let think_conn = thinking_db().unwrap();
        let sig_in_db: String = think_conn
            .query_row(
                "SELECT signature FROM thinking_records WHERE session_key = ?1 AND primary_tool_id = 'call_corrupted_1'",
                params![session_key],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sig_in_db, expected_base64);
    }

    #[test]
    fn test_delete_session_signatures_and_thinking_records_multi_tenant() {
        let _dir = TestDataDir::new();
        init_db().unwrap();

        let sig = "EiYKJGUyNDgzMGE3LTVjZDYtNDJmZS05OThiLWVlNTM5ZTcyYjljMw==";

        // 1. 准备多租户会话的思考记录
        save_thinking_record(
            "tenant_a:sess-compact",
            "fp_1",
            "thought 1",
            Some(sig),
            &[],
            &[],
            "vis 1",
        )
        .unwrap();
        save_thinking_record(
            "sess-compact",
            "fp_2",
            "thought 2",
            Some(sig),
            &[],
            &[],
            "vis 2",
        )
        .unwrap();
        save_thinking_record(
            "tenant_b:sess-other",
            "fp_3",
            "thought 3",
            Some(sig),
            &[],
            &[],
            "vis 3",
        )
        .unwrap();

        assert_eq!(
            load_thinking_records("tenant_a:sess-compact")
                .unwrap()
                .len(),
            1
        );
        assert_eq!(load_thinking_records("sess-compact").unwrap().len(), 1);
        assert_eq!(
            load_thinking_records("tenant_b:sess-other").unwrap().len(),
            1
        );

        // 2. 准备会话作用域 tool_signatures
        let scoped_key1 = format!("sess-compact\u{1f}call_1");
        let scoped_key2 = format!("tenant_a:sess-compact\u{1f}call_2");
        let scoped_key3 = format!("sess-other\u{1f}call_3");
        save_tool_signature(&scoped_key1, sig).unwrap();
        save_tool_signature(&scoped_key2, sig).unwrap();
        save_tool_signature(&scoped_key3, sig).unwrap();

        assert!(load_tool_signature(&scoped_key1).unwrap().is_some());
        assert!(load_tool_signature(&scoped_key2).unwrap().is_some());
        assert!(load_tool_signature(&scoped_key3).unwrap().is_some());

        // 3. 执行 delete_tool_signatures_for_session("sess-compact")
        let deleted_tools = delete_tool_signatures_for_session("sess-compact").unwrap();
        assert_eq!(deleted_tools, 2);
        assert!(load_tool_signature(&scoped_key1).unwrap().is_none());
        assert!(load_tool_signature(&scoped_key2).unwrap().is_none());
        assert!(load_tool_signature(&scoped_key3).unwrap().is_some());

        // 4. 执行 delete_thinking_records_for_session("sess-compact") 支持租户前缀匹配
        let deleted_records = delete_thinking_records_for_session("sess-compact").unwrap();
        assert_eq!(deleted_records, 2);
        assert_eq!(
            load_thinking_records("tenant_a:sess-compact")
                .unwrap()
                .len(),
            0
        );
        assert_eq!(load_thinking_records("sess-compact").unwrap().len(), 0);
        assert_eq!(
            load_thinking_records("tenant_b:sess-other").unwrap().len(),
            1
        );
    }

    #[test]
    fn test_lookup_signature_by_thought_snippet_gzip_compressed() {
        let _dir = TestDataDir::new();
        init_db().unwrap();

        let sig = "s".repeat(60);
        let long_thought = format!(
            "Start of long thought. {} Here is the unique marker: needle_in_compressed_thought. {} End of thought.",
            "A".repeat(200),
            "B".repeat(200)
        );
        assert!(long_thought.len() >= MIN_GZIP_THOUGHT);

        save_thinking_record(
            "sess-gzip-test",
            "fp_gzip",
            &long_thought,
            Some(&sig),
            &[],
            &[],
            "visible",
        )
        .unwrap();

        // 验证即使底层以 GZIP1 二进制压缩存储，仍能穿透解压精准定位签名
        let found = lookup_signature_by_thought_snippet("needle_in_compressed_thought");
        assert_eq!(found, Some(sig));

        // 不存在的片段应返回 None
        let not_found = lookup_signature_by_thought_snippet("non_existent_snippet_xyz");
        assert_eq!(not_found, None);
    }

    #[test]
    fn test_identical_plain_text_turns_with_distinct_anchors_never_overwrite_in_sqlite() {
        let _dir = TestDataDir::new();
        init_db().unwrap();

        let session_key = "test_tenant:sess-approval-sqlite";
        let fp = "fp_allow_json";
        let sig1 = format!("EsID{}", "A".repeat(56));
        let sig2 = format!("EtgD{}", "B".repeat(56));
        let sig3 = format!("EuID{}", "C".repeat(56));

        save_thinking_record_with_anchor(
            session_key,
            fp,
            "",
            Some(&sig1),
            &[],
            &[],
            r#"{"outcome":"allow"}"#,
            Some("anchor_req_1"),
        )
        .unwrap();
        save_thinking_record_with_anchor(
            session_key,
            fp,
            "",
            Some(&sig2),
            &[],
            &[],
            r#"{"outcome":"allow"}"#,
            Some("anchor_req_2"),
        )
        .unwrap();
        // Even with the same anchor or no thought, a distinct real signature must not overwrite sig2
        save_thinking_record_with_anchor(
            session_key,
            fp,
            "",
            Some(&sig3),
            &[],
            &[],
            r#"{"outcome":"allow"}"#,
            Some("anchor_req_2"),
        )
        .unwrap();

        let rows = load_thinking_records(session_key).unwrap();
        assert_eq!(
            rows.len(),
            3,
            "distinct completions must remain separate rows"
        );
        assert_eq!(rows[0].signature.as_deref(), Some(sig1.as_str()));
        assert_eq!(rows[0].context_anchor, "anchor_req_1");
        assert_eq!(rows[1].signature.as_deref(), Some(sig2.as_str()));
        assert_eq!(rows[2].signature.as_deref(), Some(sig3.as_str()));

        // Anchor-scoped lookup returns anchor_req_1's own signature rather than latest row
        let rec1 = load_thinking_by_fingerprint_with_anchor(session_key, fp, Some("anchor_req_1"))
            .unwrap()
            .expect("anchor_req_1 record must be found");
        assert_eq!(rec1.signature.as_deref(), Some(sig1.as_str()));

        // An unknown anchor must NOT steal an anchored turn's signature
        let missing =
            load_thinking_by_fingerprint_with_anchor(session_key, fp, Some("anchor_unknown"))
                .unwrap();
        assert!(
            missing.is_none(),
            "unknown anchor must not borrow anchored turn signature"
        );
    }
}

#[cfg(test)]
mod retention_tests {
    use super::*;
    use crate::proxy::config::LogRetentionConfig;
    use rusqlite::Connection;

    #[test]
    fn mixed_body_storage_roundtrip() {
        use crate::proxy::monitor::prompt_log_tests::{sample_log, TestDataDir};
        let _dir = TestDataDir::new();
        init_db().unwrap();
        let conn = connect_db().unwrap();
        for enabled in [false, true] {
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .unwrap();
            let start = std::time::Instant::now();
            for i in 0..8 {
                let mut log = sample_log(&format!("{enabled}-{i}"), 32768);
                log.upstream_request_body = Some("AGL1旧文本".into());
                save_log_mode(log, enabled).unwrap();
            }
            let elapsed = start.elapsed();
            let wal = std::fs::metadata(get_proxy_db_path().unwrap().with_extension("db-wal"))
                .unwrap()
                .len();
            let start = std::time::Instant::now();
            for i in 0..8 {
                let log = get_log_detail(&format!("{enabled}-{i}")).unwrap();
                assert_eq!(log.request_body.unwrap(), "q".repeat(32768));
                assert_eq!(log.response_body.unwrap(), "错".repeat(32768));
                assert_eq!(log.upstream_request_body.as_deref(), Some("AGL1旧文本"));
            }
            eprintln!(
                "storage={enabled} wal={wal} write={elapsed:?} read={:?}",
                start.elapsed()
            );
        }
        assert_eq!(
            conn.query_row(
                "SELECT count(*) FROM request_logs WHERE typeof(response_body)='blob'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            8
        );
        assert_eq!(get_all_logs_for_export().unwrap().len(), 16);
        conn.execute(
            "UPDATE request_logs SET response_body=x'41474C3100' WHERE id='true-0'",
            [],
        )
        .unwrap();
        assert!(get_log_detail("true-0").is_err());
        assert!(get_logs_summary(16, 0)
            .unwrap()
            .iter()
            .all(|x| x.response_body.is_none()));
    }
    #[test]
    fn idle_retention_does_not_rebuild_packed_legacy_logs() {
        let dir = tempfile::tempdir().unwrap();
        let conn = Connection::open(dir.path().join("logs.db")).unwrap();
        conn.execute_batch(
            "PRAGMA auto_vacuum=NONE;
            CREATE TABLE request_logs(id TEXT PRIMARY KEY, timestamp INTEGER);
            INSERT INTO request_logs VALUES ('kept', 1);",
        )
        .unwrap();
        let version = || {
            conn.pragma_query_value::<i64, _>(None, "schema_version", |r| r.get(0))
                .unwrap()
        };
        let before = version();
        assert_eq!(
            apply_retention_with_connection(&conn, &LogRetentionConfig::default()).unwrap(),
            (0, 0)
        );
        assert_eq!(version(), before, "VACUUM rebuilt an unchanged database");
    }

    #[test]
    fn retention_keeps_newest_rows_in_timestamp_index_order() {
        use crate::proxy::monitor::prompt_log_tests::{sample_log, TestDataDir};
        let _dir = TestDataDir::new();
        init_db().unwrap();
        for (id, timestamp) in [("first", 2), ("older", 1), ("second", 2), ("newest", 3)] {
            let mut log = sample_log(id, 128);
            log.timestamp = timestamp;
            save_log(log).unwrap();
        }
        let mut policy = LogRetentionConfig::default();
        policy.max_rows = 4;
        assert_eq!(apply_retention(&policy).unwrap(), (0, 0));
        policy.max_rows = 2;
        assert_eq!(apply_retention(&policy).unwrap(), (0, 2));
        assert_eq!(apply_retention(&policy).unwrap(), (0, 0));
        assert!(get_log_detail("older").is_err());
        assert!(get_log_detail("second").is_err());
        for id in ["first", "newest"] {
            assert_eq!(
                get_log_detail(id).unwrap().response_body,
                Some("错".repeat(128))
            );
        }
    }

    #[test]
    fn prompt_log_disk_budget_cleanup_and_live_config_reload() {
        use crate::proxy::monitor::prompt_log_tests::{sample_log, TestDataDir};
        let _dir = TestDataDir::new();
        init_db().unwrap();
        let mut config = crate::modules::config::load_app_config().unwrap();
        assert_eq!(
            serde_json::from_str::<LogRetentionConfig>("{}")
                .unwrap()
                .max_disk_mb,
            1024
        );
        config.proxy.log_retention.max_disk_mb = 8;
        config.proxy.log_retention.max_storage_gb = 0.0;
        crate::modules::config::save_app_config(&config).unwrap();
        save_log(sample_log("old", 300_000)).unwrap();
        let conn = connect_db().unwrap();
        reclaim_space(&conn).unwrap();
        assert!(disk_bytes(&conn).unwrap() > 1024 * 1024);
        config.proxy.log_retention.max_disk_mb = 1;
        config.proxy.log_retention.max_storage_gb = 0.0;
        crate::modules::config::save_app_config(&config).unwrap();
        save_log(sample_log("new", 4096)).unwrap();
        assert!(get_log_detail("old").is_err());
        assert_eq!(
            get_log_detail("new").unwrap().response_body,
            Some("错".repeat(4096))
        );
        assert!(disk_bytes(&conn).unwrap() <= 1024 * 1024);
        save_log(sample_log("oversize", 400_000)).unwrap();
        assert!(get_log_detail("oversize").unwrap().response_body.is_none());
        let zero_budget_policy = LogRetentionConfig {
            max_disk_mb: 0,
            max_storage_gb: 0.0,
            ..config.proxy.log_retention
        };
        assert!(
            save_log_with_connection(&conn, sample_log("no-room", 100), &zero_budget_policy)
                .is_err()
        );
        assert!(get_log_detail("no-room").is_err());
    }

    #[test]
    fn test_proxy_db_upstream_model_roundtrip() {
        use crate::proxy::monitor::prompt_log_tests::{sample_log, TestDataDir};
        let _dir = TestDataDir::new();
        init_db().unwrap();

        let mut log = sample_log("upstream-test", 100);
        log.model = Some("gpt-4o".to_string());
        log.mapped_model = Some("gemini-2.5-pro".to_string());
        log.upstream_model = Some("gemini-2.5-pro-preview-05-06".to_string());

        save_log(log.clone()).unwrap();

        let detail = get_log_detail("upstream-test").unwrap();
        assert_eq!(
            detail.upstream_model.as_deref(),
            Some("gemini-2.5-pro-preview-05-06")
        );

        let summaries = get_logs(10).unwrap();
        let found = summaries.iter().find(|l| l.id == "upstream-test").unwrap();
        assert_eq!(
            found.upstream_model.as_deref(),
            Some("gemini-2.5-pro-preview-05-06")
        );
    }

    #[test]
    fn prompt_log_legacy_headroom_rejection_preserves_history_on_retries() {
        use crate::proxy::monitor::prompt_log_tests::TestDataDir;
        let _dir = TestDataDir::new();
        let conn = Connection::open(get_proxy_db_path().unwrap()).unwrap();
        conn.execute_batch("CREATE TABLE request_logs (id TEXT PRIMARY KEY, timestamp INTEGER, method TEXT, url TEXT, status INTEGER, duration INTEGER, model TEXT, error TEXT, response_body TEXT)").unwrap();
        assert_eq!(
            conn.pragma_query_value::<i64, _>(None, "auto_vacuum", |r| r.get(0))
                .unwrap(),
            0
        );
        conn.execute_batch(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i + 1 FROM n WHERE i < 128)
             INSERT INTO request_logs (id, timestamp, response_body)
             SELECT CAST(i AS TEXT), i, zeroblob(8192) FROM n;",
        )
        .unwrap();
        reclaim_space(&conn).unwrap();
        let before = disk_bytes(&conn).unwrap();
        let budget = 2 * 1024 * 1024;
        let log_bytes = 500_000;
        assert!(before < budget);
        assert!(before + 2 * log_bytes + 64 * 1024 > budget);
        assert!(3 * log_bytes + 64 * 1024 <= budget / 5 * 4);

        for _ in 0..6 {
            assert!(make_room(&conn, budget, log_bytes).is_err());
            let counts: (i64, i64) = conn
                .query_row(
                    "SELECT COUNT(*), COUNT(response_body) FROM request_logs",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(counts, (128, 128));
            assert_eq!(disk_bytes(&conn).unwrap(), before);
        }
    }

    #[test]
    fn prompt_log_reclaims_free_pages_before_deleting_summaries() {
        use crate::proxy::monitor::prompt_log_tests::{sample_log, TestDataDir};
        let _dir = TestDataDir::new();
        init_db().unwrap();
        let conn = connect_db().unwrap();
        conn.execute_batch(
            "INSERT INTO request_logs (id, timestamp, response_body) VALUES
             ('old-1', 1, zeroblob(2097152)), ('old-2', 2, zeroblob(2097152)),
             ('old-3', 3, zeroblob(2097152));",
        )
        .unwrap();
        reclaim_space(&conn).unwrap();
        assert!(disk_bytes(&conn).unwrap() > 6 * 1024 * 1024);
        let policy = LogRetentionConfig {
            max_disk_mb: 1,
            max_storage_gb: 0.0,
            ..LogRetentionConfig::default()
        };

        save_log_with_connection(&conn, sample_log("new", 100), &policy).unwrap();

        let counts: (i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), COUNT(response_body) FROM request_logs WHERE id != 'new'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(counts, (0, 0));
        assert_eq!(
            get_log_detail("new").unwrap().response_body,
            Some("错".repeat(100))
        );
        assert!(disk_bytes(&conn).unwrap() <= 1024 * 1024);
    }

    #[test]
    fn clears_old_bodies_and_limits_rows() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE request_logs (id TEXT PRIMARY KEY, timestamp INTEGER, request_body TEXT, upstream_request_body TEXT, response_body TEXT)").unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        conn.execute(
            "INSERT INTO request_logs VALUES ('retained-with-old-body', ?1, 'request', NULL, 'response')",
            [now - 25 * 3600 * 1000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO request_logs VALUES ('new-1', ?1, NULL, NULL, NULL)",
            [now - 30 * 3600 * 1000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO request_logs VALUES ('deleted-1', ?1, NULL, NULL, NULL)",
            [now - 35 * 3600 * 1000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO request_logs VALUES ('deleted-2', ?1, NULL, NULL, NULL)",
            [now - 40 * 3600 * 1000],
        )
        .unwrap();
        let policy = LogRetentionConfig {
            max_body_age_hours: 24,
            max_age_days: 30,
            max_rows: 2,
            ..LogRetentionConfig::default()
        };
        let (cleared, deleted) = apply_retention_with_connection(&conn, &policy).unwrap();
        assert_eq!(cleared, 0);
        assert_eq!(deleted, 2);
        let body: Option<String> = conn
            .query_row(
                "SELECT request_body FROM request_logs WHERE id = 'retained-with-old-body'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(body, Some("request".to_string()));
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM request_logs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }
}

/// Cleanup old logs (keep last N days)
pub fn cleanup_old_logs(days: i64) -> Result<usize, String> {
    let conn = connect_db()?;

    // Note: Request log timestamp is stored in milliseconds (chrono::Utc::now().timestamp_millis())
    let cutoff_timestamp_ms = chrono::Utc::now().timestamp_millis() - (days * 24 * 3600 * 1000);

    let deleted = conn
        .execute(
            "DELETE FROM request_logs WHERE timestamp < ?1",
            [cutoff_timestamp_ms],
        )
        .map_err(|e| e.to_string())?;

    // Only execute VACUUM when substantial rows were deleted to avoid saturating disk I/O on startup
    if deleted >= 500 {
        let _guard = LOG_WRITE_LOCK.lock().ok();
        reset_proxy_log_write_db();
        if let Err(e) = conn.execute("VACUUM", []) {
            tracing::warn!("VACUUM failed after log cleanup: {}", e);
        }
    }

    Ok(deleted)
}

/// Limit maximum log count (keep newest N records)
#[allow(dead_code)]
pub fn limit_max_logs(max_count: usize) -> Result<usize, String> {
    let conn = connect_db()?;

    let deleted = conn
        .execute(
            "DELETE FROM request_logs WHERE id NOT IN (
            SELECT id FROM request_logs ORDER BY timestamp DESC LIMIT ?1
        )",
            [max_count],
        )
        .map_err(|e| e.to_string())?;

    // Only execute VACUUM when substantial rows were deleted
    if deleted >= 500 {
        let _guard = LOG_WRITE_LOCK.lock().ok();
        reset_proxy_log_write_db();
        if let Err(e) = conn.execute("VACUUM", []) {
            tracing::warn!("VACUUM failed after limit_max_logs: {}", e);
        }
    }

    Ok(deleted)
}

pub fn clear_logs() -> Result<(), String> {
    let _guard = LOG_WRITE_LOCK.lock().map_err(|e| e.to_string())?;
    reset_proxy_log_write_db();
    let conn = connect_db()?;
    conn.execute("DELETE FROM request_logs", [])
        .map_err(|e| e.to_string())?;
    // Full vacuum to reclaim all disk space immediately
    let _ = conn.execute("VACUUM", []);
    let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    Ok(())
}

/// Get total count of logs in database
pub fn get_logs_count() -> Result<u64, String> {
    let conn = connect_db()?;

    let count: u64 = conn
        .query_row("SELECT COUNT(*) FROM request_logs", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;

    Ok(count)
}

/// Get count of logs matching search filter
/// filter: search text to match in url, method, model, or status
/// errors_only: if true, only count logs with error status (excluding 101 Switching Protocols and 2xx/3xx)
pub fn get_logs_count_filtered(filter: &str, errors_only: bool) -> Result<u64, String> {
    let conn = connect_db()?;

    let filter_pattern = format!("%{}%", filter);

    let sql = if errors_only {
        "SELECT COUNT(*) FROM request_logs WHERE status != 101 AND (status < 200 OR status >= 400)"
    } else if filter.is_empty() {
        "SELECT COUNT(*) FROM request_logs"
    } else {
        "SELECT COUNT(*) FROM request_logs WHERE
            (url LIKE ?1 OR method LIKE ?1 OR model LIKE ?1 OR CAST(status AS TEXT) LIKE ?1 OR account_email LIKE ?1)"
    };

    let count: u64 = if filter.is_empty() && !errors_only {
        conn.query_row(sql, [], |row| row.get(0))
    } else if errors_only {
        conn.query_row(sql, [], |row| row.get(0))
    } else {
        conn.query_row(sql, [&filter_pattern], |row| row.get(0))
    }
    .map_err(|e| e.to_string())?;

    Ok(count)
}

/// Get logs with search filter and pagination
/// filter: search text to match in url, method, model, or status
/// errors_only: if true, only return logs with error status (excluding 101 Switching Protocols and 2xx/3xx)
pub fn get_logs_filtered(
    filter: &str,
    errors_only: bool,
    limit: usize,
    offset: usize,
) -> Result<Vec<ProxyRequestLog>, String> {
    let conn = connect_db()?;

    let filter_pattern = format!("%{}%", filter);

    let sql = if errors_only {
        "SELECT id, timestamp, method, url, status, duration, model, substr(error, 1, 1024),
                NULL as request_body, NULL as upstream_request_body, NULL as response_body,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens, account_email, mapped_model, protocol, client_ip, username,
                NULL as request_headers, NULL as upstream_request_headers, response_headers,
                session_id, upstream_model
         FROM request_logs
         WHERE status != 101 AND (status < 200 OR status >= 400)
         ORDER BY timestamp DESC
         LIMIT ?1 OFFSET ?2"
    } else if filter.is_empty() {
        "SELECT id, timestamp, method, url, status, duration, model, substr(error, 1, 1024),
                NULL as request_body, NULL as upstream_request_body, NULL as response_body,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens, account_email, mapped_model, protocol, client_ip, username,
                NULL as request_headers, NULL as upstream_request_headers, response_headers,
                session_id, upstream_model
         FROM request_logs
         ORDER BY timestamp DESC
         LIMIT ?1 OFFSET ?2"
    } else {
        "SELECT id, timestamp, method, url, status, duration, model, substr(error, 1, 1024),
                NULL as request_body, NULL as upstream_request_body, NULL as response_body,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens, account_email, mapped_model, protocol, client_ip, username,
                NULL as request_headers, NULL as upstream_request_headers, response_headers,
                session_id, upstream_model
         FROM request_logs
         WHERE (url LIKE ?3 OR method LIKE ?3 OR model LIKE ?3 OR CAST(status AS TEXT) LIKE ?3 OR account_email LIKE ?3 OR client_ip LIKE ?3 OR session_id LIKE ?3)
         ORDER BY timestamp DESC
         LIMIT ?1 OFFSET ?2"
    };

    let logs: Vec<ProxyRequestLog> = if filter.is_empty() && !errors_only {
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let logs_iter = stmt
            .query_map([limit, offset], map_request_log_row)
            .map_err(|e| e.to_string())?;
        logs_iter.filter_map(|r| r.ok()).collect()
    } else if errors_only {
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let logs_iter = stmt
            .query_map([limit, offset], map_request_log_row)
            .map_err(|e| e.to_string())?;
        logs_iter.filter_map(|r| r.ok()).collect()
    } else {
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let logs_iter = stmt
            .query_map(
                rusqlite::params![limit, offset, filter_pattern],
                map_request_log_row,
            )
            .map_err(|e| e.to_string())?;
        logs_iter.filter_map(|r| r.ok()).collect()
    };

    Ok(logs)
}

/// Get all logs with full details for export
pub fn get_all_logs_for_export() -> Result<Vec<ProxyRequestLog>, String> {
    let conn = connect_db()?;

    let mut stmt = conn
        .prepare(
            "SELECT id, timestamp, method, url, status, duration, model, error,
                request_body, upstream_request_body, response_body, input_tokens, output_tokens,
                cached_tokens, reasoning_tokens, account_email, mapped_model, protocol, client_ip, username,
                request_headers, upstream_request_headers, response_headers,
                session_id, upstream_model
         FROM request_logs
         ORDER BY timestamp DESC",
        )
        .map_err(|e| e.to_string())?;

    let logs_iter = stmt
        .query_map([], map_request_log_row)
        .map_err(|e| e.to_string())?;

    let mut logs = Vec::new();
    for log in logs_iter {
        logs.push(log.map_err(|e| e.to_string())?);
    }
    Ok(logs)
}

// ... existing code ...

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IpTokenStats {
    pub client_ip: String,
    pub total_tokens: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub request_count: i64,
    pub username: Option<String>,
}

/// Get token usage grouped by IP
pub fn get_token_usage_by_ip(limit: usize, hours: i64) -> Result<Vec<IpTokenStats>, String> {
    let conn = connect_db()?;

    // Fix: Database stores timestamp in milliseconds, but we were calculating 'since' in seconds
    // Convert 'hours' to milliseconds
    let since = chrono::Utc::now().timestamp_millis() - (hours * 3600 * 1000);

    // [FIX] 不再从 request_logs 表获取 username，因为该字段可能为空
    // 先获取 IP 统计数据，然后再单独查询每个 IP 的用户名
    let mut stmt = conn
        .prepare(
            "SELECT
            client_ip,
            COALESCE(SUM(input_tokens), 0) + COALESCE(SUM(output_tokens), 0) as total,
            COALESCE(SUM(input_tokens), 0) as input,
            COALESCE(SUM(output_tokens), 0) as output,
            COUNT(*) as cnt
         FROM request_logs
         WHERE timestamp >= ?1 AND client_ip IS NOT NULL AND client_ip != ''
         GROUP BY client_ip
         ORDER BY total DESC
         LIMIT ?2",
        )
        .map_err(|e| e.to_string())?;

    let rows = stmt
        .query_map(params![since, limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })
        .map_err(|e| e.to_string())?;

    let mut stats = Vec::new();
    for row in rows {
        let (client_ip, total_tokens, input_tokens, output_tokens, request_count) =
            row.map_err(|e| e.to_string())?;

        // 从 user_token_db 获取该 IP 关联的用户名
        // 这比从 request_logs 获取更可靠，因为 token_ip_bindings 表在每次 User Token 使用时都会更新
        let username =
            crate::modules::user_token_db::get_username_for_ip(&client_ip).unwrap_or(None);

        stats.push(IpTokenStats {
            client_ip,
            total_tokens,
            input_tokens,
            output_tokens,
            request_count,
            username,
        });
    }

    Ok(stats)
}

#[cfg(test)]
mod ping_tests {
    use super::*;

    struct TempEnvGuard {
        prev: Option<String>,
        dir: PathBuf,
    }

    impl Drop for TempEnvGuard {
        fn drop(&mut self) {
            if let Some(ref prev) = self.prev {
                std::env::set_var("ABV_DATA_DIR", prev);
            } else {
                std::env::remove_var("ABV_DATA_DIR");
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn ping_covers_missing_initialized_corrupt_and_locked_db() {
        let _config_lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _env_lock = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var("ABV_DATA_DIR").ok();
        let temp_dir = std::env::temp_dir().join(format!(
            "ag_proxy_db_ping_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let _restore = TempEnvGuard {
            prev,
            dir: temp_dir.clone(),
        };
        std::env::set_var("ABV_DATA_DIR", &temp_dir);

        // 1. Missing DB file inside an existing data dir is OK (first-boot pre-init)
        assert!(ping().is_ok());

        // 2. Missing/unusable parent dir fails without mutating process-global ABV_DATA_DIR
        let missing_db = temp_dir.join("nonexistent_subdir").join("proxy_logs.db");
        assert!(ping_path(&missing_db).is_err());
        let blocker_file = temp_dir.join("not_a_dir");
        std::fs::write(&blocker_file, b"file").unwrap();
        assert!(ping_path(&blocker_file.join("proxy_logs.db")).is_err());

        // 3. Initialized WAL DB succeeds
        init_db().expect("init proxy_db");
        assert!(ping().is_ok());

        // 4. Exclusively locked DB (journal_mode=DELETE + BEGIN EXCLUSIVE) blocks readers and fails once busy_timeout expires
        let db_path = get_proxy_db_path().unwrap();
        let locker = Connection::open(&db_path).expect("open locker connection");
        locker
            .execute_batch("PRAGMA journal_mode = DELETE; BEGIN EXCLUSIVE;")
            .expect("acquire exclusive lock");
        let locked_res = ping();
        let _ = locker.execute_batch("ROLLBACK;");
        drop(locker);
        assert!(
            locked_res.is_err(),
            "ping must fail when SQLite is exclusively locked"
        );

        // 5. Corrupted DB file fails page-1 schema read
        std::fs::write(&db_path, b"not-a-valid-sqlite-header-payload").unwrap();
        assert!(
            ping().is_err(),
            "ping must fail when SQLite file is corrupted"
        );
    }

    #[test]
    fn test_proxy_db_101_treated_as_success_not_error() {
        let _config_lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _env_lock = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var("ABV_DATA_DIR").ok();
        let temp_dir =
            std::env::temp_dir().join(format!("ag_proxy_db_101_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let _restore = TempEnvGuard {
            prev,
            dir: temp_dir,
        };
        std::env::set_var("ABV_DATA_DIR", &_restore.dir);

        init_db().expect("init proxy_db");

        let make_log = |id: &str, method: &str, status: u16| -> ProxyRequestLog {
            serde_json::from_value(serde_json::json!({
                "id": id,
                "timestamp": chrono::Utc::now().timestamp_millis(),
                "method": method,
                "url": "/v1/responses",
                "status": status,
                "duration": 15
            }))
            .unwrap()
        };

        save_log(make_log("log-101", "GET", 101)).expect("save 101");
        save_log(make_log("log-200", "POST", 200)).expect("save 200");
        save_log(make_log("log-500", "POST", 500)).expect("save 500");

        let stats = get_stats().expect("get_stats");
        assert_eq!(stats.total_requests, 3);
        assert_eq!(stats.success_count, 2);
        assert_eq!(stats.error_count, 1);

        let err_count = get_logs_count_filtered("", true).expect("get_logs_count_filtered");
        assert_eq!(err_count, 1);

        let err_logs = get_logs_filtered("", true, 10, 0).expect("get_logs_filtered");
        assert_eq!(err_logs.len(), 1);
        assert_eq!(err_logs[0].id, "log-500");
    }
}
