//! Security Database Module
//! 安全监控相关的数据库操作

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// IP 访问日志
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpAccessLog {
    pub id: String,
    pub client_ip: String,
    pub timestamp: i64,
    pub method: Option<String>,
    pub path: Option<String>,
    pub user_agent: Option<String>,
    pub status: Option<i32>,
    pub duration: Option<i64>,
    pub api_key_hash: Option<String>,
    pub blocked: bool,
    pub block_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

/// IP 黑名单条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpBlacklistEntry {
    pub id: String,
    pub ip_pattern: String,
    pub reason: Option<String>,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub created_by: String,
    pub hit_count: i64,
}

/// IP 白名单条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpWhitelistEntry {
    pub id: String,
    pub ip_pattern: String,
    pub description: Option<String>,
    pub created_at: i64,
}

/// IP 统计概览
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpStats {
    pub total_requests: u64,
    pub unique_ips: u64,
    pub blocked_count: u64,
    pub today_requests: u64,
    pub blacklist_count: u64,
    pub whitelist_count: u64,
}

/// IP 访问排行
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpRanking {
    pub client_ip: String,
    pub request_count: u64,
    pub last_seen: i64,
    pub is_blocked: bool,
}

/// 获取安全数据库路径
pub fn get_security_db_path() -> Result<PathBuf, String> {
    let data_dir = crate::modules::account::get_data_dir()?;
    Ok(data_dir.join("security.db"))
}

/// 连接数据库
fn connect_db() -> Result<Connection, String> {
    let db_path = get_security_db_path()?;
    let conn = Connection::open(db_path).map_err(|e| e.to_string())?;

    // Enable WAL mode for better concurrency
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(|e| e.to_string())?;

    // Set busy timeout
    conn.pragma_update(None, "busy_timeout", 5000)
        .map_err(|e| e.to_string())?;

    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(|e| e.to_string())?;

    Ok(conn)
}

/// 初始化安全数据库
pub fn init_db() -> Result<(), String> {
    let conn = connect_db()?;
    init_db_with_conn(&conn)
}

fn init_db_with_conn(conn: &Connection) -> Result<(), String> {
    // IP 访问日志表
    conn.execute(
        "CREATE TABLE IF NOT EXISTS ip_access_logs (
            id TEXT PRIMARY KEY,
            client_ip TEXT NOT NULL,
            timestamp INTEGER NOT NULL,
            method TEXT,
            path TEXT,
            user_agent TEXT,
            status INTEGER,
            duration INTEGER,
            api_key_hash TEXT,
            blocked INTEGER DEFAULT 0,
            block_reason TEXT
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // IP 黑名单表
    conn.execute(
        "CREATE TABLE IF NOT EXISTS ip_blacklist (
            id TEXT PRIMARY KEY,
            ip_pattern TEXT NOT NULL UNIQUE,
            reason TEXT,
            created_at INTEGER NOT NULL,
            expires_at INTEGER,
            created_by TEXT DEFAULT 'manual',
            hit_count INTEGER DEFAULT 0
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // IP 白名单表
    conn.execute(
        "CREATE TABLE IF NOT EXISTS ip_whitelist (
            id TEXT PRIMARY KEY,
            ip_pattern TEXT NOT NULL UNIQUE,
            description TEXT,
            created_at INTEGER NOT NULL
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // 创建索引
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_ip_access_ip ON ip_access_logs (client_ip)",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_ip_access_timestamp ON ip_access_logs (timestamp DESC)",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_ip_access_blocked ON ip_access_logs (blocked)",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_blacklist_pattern ON ip_blacklist (ip_pattern)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Migration: Add username column to ip_access_logs
    let _ = conn.execute("ALTER TABLE ip_access_logs ADD COLUMN username TEXT", []);

    Ok(())
}

// ============================================================================
// IP 访问日志操作
// ============================================================================

/// 保存 IP 访问日志
pub fn save_ip_access_log(log: &IpAccessLog) -> Result<(), String> {
    let conn = connect_db()?;

    conn.execute(
        "INSERT INTO ip_access_logs (id, client_ip, timestamp, method, path, user_agent, status, duration, api_key_hash, blocked, block_reason, username)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            log.id,
            log.client_ip,
            log.timestamp,
            log.method,
            log.path,
            log.user_agent,
            log.status,
            log.duration,
            log.api_key_hash,
            log.blocked,
            log.block_reason,
            log.username,
        ],
    )
    .map_err(|e| e.to_string())?;

    Ok(())
}

fn escape_like_pattern(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len() + 2);
    escaped.push('%');
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            _ => escaped.push(ch),
        }
    }
    escaped.push('%');
    escaped
}

fn map_ip_access_log_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<IpAccessLog> {
    Ok(IpAccessLog {
        id: row.get(0)?,
        client_ip: row.get(1)?,
        timestamp: row.get(2)?,
        method: row.get(3)?,
        path: row.get(4)?,
        user_agent: row.get(5)?,
        status: row.get(6)?,
        duration: row.get(7)?,
        api_key_hash: row.get(8)?,
        blocked: row.get::<_, i32>(9)? != 0,
        block_reason: row.get(10)?,
        username: row.get(11).unwrap_or(None),
    })
}

/// 获取 IP 访问日志 (分页)
pub fn get_ip_access_logs(
    limit: usize,
    offset: usize,
    ip_filter: Option<&str>,
    blocked_only: bool,
) -> Result<Vec<IpAccessLog>, String> {
    let conn = connect_db()?;
    get_ip_access_logs_with_conn(&conn, limit, offset, ip_filter, blocked_only)
}

fn get_ip_access_logs_with_conn(
    conn: &Connection,
    limit: usize,
    offset: usize,
    ip_filter: Option<&str>,
    blocked_only: bool,
) -> Result<Vec<IpAccessLog>, String> {
    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
    let offset_i64 = i64::try_from(offset).unwrap_or(i64::MAX);

    let mut logs = Vec::new();
    match (blocked_only, ip_filter) {
        (true, Some(ip)) => {
            let pattern = escape_like_pattern(ip);
            let mut stmt = conn
                .prepare(
                    "SELECT id, client_ip, timestamp, method, path, user_agent, status, duration, api_key_hash, blocked, block_reason, username
                     FROM ip_access_logs
                     WHERE blocked = 1 AND client_ip LIKE ?1 ESCAPE '\\'
                     ORDER BY timestamp DESC
                     LIMIT ?2 OFFSET ?3",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(
                    params![pattern, limit_i64, offset_i64],
                    map_ip_access_log_row,
                )
                .map_err(|e| e.to_string())?;
            for log in rows {
                logs.push(log.map_err(|e| e.to_string())?);
            }
        }
        (true, None) => {
            let mut stmt = conn
                .prepare(
                    "SELECT id, client_ip, timestamp, method, path, user_agent, status, duration, api_key_hash, blocked, block_reason, username
                     FROM ip_access_logs
                     WHERE blocked = 1
                     ORDER BY timestamp DESC
                     LIMIT ?1 OFFSET ?2",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![limit_i64, offset_i64], map_ip_access_log_row)
                .map_err(|e| e.to_string())?;
            for log in rows {
                logs.push(log.map_err(|e| e.to_string())?);
            }
        }
        (false, Some(ip)) => {
            let pattern = escape_like_pattern(ip);
            let mut stmt = conn
                .prepare(
                    "SELECT id, client_ip, timestamp, method, path, user_agent, status, duration, api_key_hash, blocked, block_reason, username
                     FROM ip_access_logs
                     WHERE client_ip LIKE ?1 ESCAPE '\\'
                     ORDER BY timestamp DESC
                     LIMIT ?2 OFFSET ?3",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(
                    params![pattern, limit_i64, offset_i64],
                    map_ip_access_log_row,
                )
                .map_err(|e| e.to_string())?;
            for log in rows {
                logs.push(log.map_err(|e| e.to_string())?);
            }
        }
        (false, None) => {
            let mut stmt = conn
                .prepare(
                    "SELECT id, client_ip, timestamp, method, path, user_agent, status, duration, api_key_hash, blocked, block_reason, username
                     FROM ip_access_logs
                     ORDER BY timestamp DESC
                     LIMIT ?1 OFFSET ?2",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![limit_i64, offset_i64], map_ip_access_log_row)
                .map_err(|e| e.to_string())?;
            for log in rows {
                logs.push(log.map_err(|e| e.to_string())?);
            }
        }
    }
    Ok(logs)
}

/// 获取 IP 统计概览
pub fn get_ip_stats() -> Result<IpStats, String> {
    let conn = connect_db()?;
    get_ip_stats_with_conn(&conn)
}

fn get_ip_stats_with_conn(conn: &Connection) -> Result<IpStats, String> {
    let today_start = chrono::Utc::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp();

    let (total_requests, unique_ips, blocked_count, today_requests): (u64, u64, u64, u64) = conn
        .query_row(
            "SELECT
                COUNT(*) as total,
                COUNT(DISTINCT client_ip) as unique_ips,
                COALESCE(SUM(CASE WHEN blocked = 1 THEN 1 ELSE 0 END), 0) as blocked,
                COALESCE(SUM(CASE WHEN timestamp >= ?1 THEN 1 ELSE 0 END), 0) as today
             FROM ip_access_logs",
            [today_start],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|e| e.to_string())?;

    let blacklist_count: u64 = conn
        .query_row("SELECT COUNT(*) FROM ip_blacklist", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;

    let whitelist_count: u64 = conn
        .query_row("SELECT COUNT(*) FROM ip_whitelist", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;

    Ok(IpStats {
        total_requests,
        unique_ips,
        blocked_count,
        today_requests,
        blacklist_count,
        whitelist_count,
    })
}

/// 获取 TOP N IP 访问排行
pub fn get_top_ips(limit: usize, hours: i64) -> Result<Vec<IpRanking>, String> {
    let conn = connect_db()?;

    let since = chrono::Utc::now().timestamp() - (hours * 3600);

    let mut stmt = conn
        .prepare(
            "SELECT client_ip, COUNT(*) as cnt, MAX(timestamp) as last_seen
             FROM ip_access_logs
             WHERE timestamp >= ?1
             GROUP BY client_ip
             ORDER BY cnt DESC
             LIMIT ?2",
        )
        .map_err(|e| e.to_string())?;

    let rankings_iter = stmt
        .query_map([since, limit as i64], |row| {
            Ok(IpRanking {
                client_ip: row.get(0)?,
                request_count: row.get(1)?,
                last_seen: row.get(2)?,
                is_blocked: false, // 稍后填充
            })
        })
        .map_err(|e| e.to_string())?;

    let mut rankings = Vec::new();
    for r in rankings_iter {
        let mut ranking = r.map_err(|e| e.to_string())?;
        // 检查是否在黑名单中
        ranking.is_blocked = is_ip_in_blacklist(&ranking.client_ip)?;
        rankings.push(ranking);
    }

    Ok(rankings)
}

/// 清理旧的 IP 访问日志
pub fn cleanup_old_ip_logs(days: i64) -> Result<usize, String> {
    let conn = connect_db()?;

    let cutoff_timestamp = chrono::Utc::now().timestamp() - (days * 24 * 3600);

    let deleted = conn
        .execute(
            "DELETE FROM ip_access_logs WHERE timestamp < ?1",
            [cutoff_timestamp],
        )
        .map_err(|e| e.to_string())?;

    // VACUUM to reclaim space
    conn.execute("VACUUM", []).map_err(|e| e.to_string())?;

    Ok(deleted)
}

// ============================================================================
// 黑名单操作
// ============================================================================

/// 添加 IP 到黑名单
pub fn add_to_blacklist(
    ip_pattern: &str,
    reason: Option<&str>,
    expires_at: Option<i64>,
    created_by: &str,
) -> Result<IpBlacklistEntry, String> {
    let conn = connect_db()?;

    let id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp();

    conn.execute(
        "INSERT INTO ip_blacklist (id, ip_pattern, reason, created_at, expires_at, created_by, hit_count)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
        params![id, ip_pattern, reason, now, expires_at, created_by],
    )
    .map_err(|e| e.to_string())?;

    Ok(IpBlacklistEntry {
        id,
        ip_pattern: ip_pattern.to_string(),
        reason: reason.map(|s| s.to_string()),
        created_at: now,
        expires_at,
        created_by: created_by.to_string(),
        hit_count: 0,
    })
}

/// 从黑名单移除
pub fn remove_from_blacklist(id: &str) -> Result<(), String> {
    let conn = connect_db()?;

    conn.execute("DELETE FROM ip_blacklist WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;

    Ok(())
}

/// 获取黑名单列表
pub fn get_blacklist() -> Result<Vec<IpBlacklistEntry>, String> {
    let conn = connect_db()?;

    let mut stmt = conn
        .prepare(
            "SELECT id, ip_pattern, reason, created_at, expires_at, created_by, hit_count
             FROM ip_blacklist
             ORDER BY created_at DESC",
        )
        .map_err(|e| e.to_string())?;

    let entries_iter = stmt
        .query_map([], |row| {
            Ok(IpBlacklistEntry {
                id: row.get(0)?,
                ip_pattern: row.get(1)?,
                reason: row.get(2)?,
                created_at: row.get(3)?,
                expires_at: row.get(4)?,
                created_by: row.get(5)?,
                hit_count: row.get(6)?,
            })
        })
        .map_err(|e| e.to_string())?;

    let mut entries = Vec::new();
    for e in entries_iter {
        entries.push(e.map_err(|e| e.to_string())?);
    }
    Ok(entries)
}

/// 检查 IP 是否在黑名单中
pub fn is_ip_in_blacklist(ip: &str) -> Result<bool, String> {
    get_blacklist_entry_for_ip(ip).map(|entry| entry.is_some())
}

/// 获取 IP 对应的黑名单条目（如果存在）
pub fn get_blacklist_entry_for_ip(ip: &str) -> Result<Option<IpBlacklistEntry>, String> {
    let conn = connect_db()?;
    let now = chrono::Utc::now().timestamp();

    // 清理过期的黑名单条目
    let _ = conn.execute(
        "DELETE FROM ip_blacklist WHERE expires_at IS NOT NULL AND expires_at < ?1",
        [now],
    );

    // 精确匹配
    let entry_result = conn.query_row(
        "SELECT id, ip_pattern, reason, created_at, expires_at, created_by, hit_count
         FROM ip_blacklist WHERE ip_pattern = ?1",
        [ip],
        |row| {
            Ok(IpBlacklistEntry {
                id: row.get(0)?,
                ip_pattern: row.get(1)?,
                reason: row.get(2)?,
                created_at: row.get(3)?,
                expires_at: row.get(4)?,
                created_by: row.get(5)?,
                hit_count: row.get(6)?,
            })
        },
    );

    if let Ok(entry) = entry_result {
        // 增加命中计数
        let _ = conn.execute(
            "UPDATE ip_blacklist SET hit_count = hit_count + 1 WHERE ip_pattern = ?1",
            [ip],
        );
        return Ok(Some(entry));
    }

    // CIDR 匹配与 IP 等价匹配
    let entries = get_blacklist()?;
    for entry in entries {
        if entry.ip_pattern.contains('/') {
            if cidr_match(ip, &entry.ip_pattern) {
                // 增加命中计数
                let _ = conn.execute(
                    "UPDATE ip_blacklist SET hit_count = hit_count + 1 WHERE id = ?1",
                    [&entry.id],
                );
                return Ok(Some(entry));
            }
        } else if let (Ok(client_addr), Ok(entry_addr)) = (
            ip.trim()
                .trim_matches('[')
                .trim_matches(']')
                .parse::<std::net::IpAddr>(),
            entry
                .ip_pattern
                .trim()
                .trim_matches('[')
                .trim_matches(']')
                .parse::<std::net::IpAddr>(),
        ) {
            if client_addr == entry_addr {
                let _ = conn.execute(
                    "UPDATE ip_blacklist SET hit_count = hit_count + 1 WHERE id = ?1",
                    [&entry.id],
                );
                return Ok(Some(entry));
            }
        }
    }

    Ok(None)
}

/// CIDR 匹配 (同时支持 IPv4 和 IPv6)
fn cidr_match(ip: &str, cidr: &str) -> bool {
    let parts: Vec<&str> = cidr.split('/').collect();
    if parts.len() != 2 {
        return false;
    }

    let network = parts[0].trim();
    let prefix_len: u8 = match parts[1].trim().parse() {
        Ok(p) => p,
        Err(_) => return false,
    };

    let ip_clean = ip.trim().trim_matches('[').trim_matches(']');
    let net_clean = network.trim_matches('[').trim_matches(']');

    let ip_addr: std::net::IpAddr = match ip_clean.parse() {
        Ok(addr) => addr,
        Err(_) => return false,
    };
    let net_addr: std::net::IpAddr = match net_clean.parse() {
        Ok(addr) => addr,
        Err(_) => return false,
    };

    // 尝试展开 IPv4-mapped
    let ip_addr = match ip_addr {
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                std::net::IpAddr::V4(v4)
            } else {
                std::net::IpAddr::V6(v6)
            }
        }
        v4 => v4,
    };
    let net_addr = match net_addr {
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                std::net::IpAddr::V4(v4)
            } else {
                std::net::IpAddr::V6(v6)
            }
        }
        v4 => v4,
    };

    match (ip_addr, net_addr) {
        (std::net::IpAddr::V4(ip_v4), std::net::IpAddr::V4(net_v4)) => {
            if prefix_len > 32 {
                return false;
            }
            let ip_u32 = u32::from_be_bytes(ip_v4.octets());
            let net_u32 = u32::from_be_bytes(net_v4.octets());
            let mask = if prefix_len == 0 {
                0
            } else {
                !0u32 << (32 - prefix_len)
            };
            (ip_u32 & mask) == (net_u32 & mask)
        }
        (std::net::IpAddr::V6(ip_v6), std::net::IpAddr::V6(net_v6)) => {
            if prefix_len > 128 {
                return false;
            }
            let ip_u128 = u128::from_be_bytes(ip_v6.octets());
            let net_u128 = u128::from_be_bytes(net_v6.octets());
            let mask = if prefix_len == 0 {
                0
            } else {
                !0u128 << (128 - prefix_len)
            };
            (ip_u128 & mask) == (net_u128 & mask)
        }
        _ => false,
    }
}

// ============================================================================
// 白名单操作
// ============================================================================

/// 添加 IP 到白名单
pub fn add_to_whitelist(
    ip_pattern: &str,
    description: Option<&str>,
) -> Result<IpWhitelistEntry, String> {
    let conn = connect_db()?;

    let id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp();

    conn.execute(
        "INSERT INTO ip_whitelist (id, ip_pattern, description, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![id, ip_pattern, description, now],
    )
    .map_err(|e| e.to_string())?;

    Ok(IpWhitelistEntry {
        id,
        ip_pattern: ip_pattern.to_string(),
        description: description.map(|s| s.to_string()),
        created_at: now,
    })
}

/// 从白名单移除
pub fn remove_from_whitelist(id: &str) -> Result<(), String> {
    let conn = connect_db()?;

    conn.execute("DELETE FROM ip_whitelist WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;

    Ok(())
}

/// 获取白名单列表
pub fn get_whitelist() -> Result<Vec<IpWhitelistEntry>, String> {
    let conn = connect_db()?;

    let mut stmt = conn
        .prepare(
            "SELECT id, ip_pattern, description, created_at
             FROM ip_whitelist
             ORDER BY created_at DESC",
        )
        .map_err(|e| e.to_string())?;

    let entries_iter = stmt
        .query_map([], |row| {
            Ok(IpWhitelistEntry {
                id: row.get(0)?,
                ip_pattern: row.get(1)?,
                description: row.get(2)?,
                created_at: row.get(3)?,
            })
        })
        .map_err(|e| e.to_string())?;

    let mut entries = Vec::new();
    for e in entries_iter {
        entries.push(e.map_err(|e| e.to_string())?);
    }
    Ok(entries)
}

/// 检查 IP 是否在白名单中
pub fn is_ip_in_whitelist(ip: &str) -> Result<bool, String> {
    let conn = connect_db()?;

    // 精确匹配
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM ip_whitelist WHERE ip_pattern = ?1",
            [ip],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;

    if count > 0 {
        return Ok(true);
    }

    // CIDR 匹配与 IP 等价匹配
    let entries = get_whitelist()?;
    for entry in entries {
        if entry.ip_pattern.contains('/') {
            if cidr_match(ip, &entry.ip_pattern) {
                return Ok(true);
            }
        } else if let (Ok(client_addr), Ok(entry_addr)) = (
            ip.trim()
                .trim_matches('[')
                .trim_matches(']')
                .parse::<std::net::IpAddr>(),
            entry
                .ip_pattern
                .trim()
                .trim_matches('[')
                .trim_matches(']')
                .parse::<std::net::IpAddr>(),
        ) {
            if client_addr == entry_addr {
                return Ok(true);
            }
        }
    }

    Ok(false)
}

/// 清空所有 IP 访问日志
pub fn clear_ip_access_logs() -> Result<(), String> {
    let conn = connect_db()?;
    conn.execute("DELETE FROM ip_access_logs", [])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 获取 IP 访问日志总数
pub fn get_ip_access_logs_count(
    ip_filter: Option<&str>,
    blocked_only: bool,
) -> Result<u64, String> {
    let conn = connect_db()?;
    get_ip_access_logs_count_with_conn(&conn, ip_filter, blocked_only)
}

fn get_ip_access_logs_count_with_conn(
    conn: &Connection,
    ip_filter: Option<&str>,
    blocked_only: bool,
) -> Result<u64, String> {
    let count: u64 = match (blocked_only, ip_filter) {
        (true, Some(ip)) => {
            let pattern = escape_like_pattern(ip);
            conn.query_row(
                "SELECT COUNT(*) FROM ip_access_logs WHERE blocked = 1 AND client_ip LIKE ?1 ESCAPE '\\'",
                params![pattern],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?
        }
        (true, None) => conn
            .query_row(
                "SELECT COUNT(*) FROM ip_access_logs WHERE blocked = 1",
                [],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?,
        (false, Some(ip)) => {
            let pattern = escape_like_pattern(ip);
            conn.query_row(
                "SELECT COUNT(*) FROM ip_access_logs WHERE client_ip LIKE ?1 ESCAPE '\\'",
                params![pattern],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?
        }
        (false, None) => conn
            .query_row("SELECT COUNT(*) FROM ip_access_logs", [], |row| row.get(0))
            .map_err(|e| e.to_string())?,
    };

    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_ip_stats_on_empty_table_returns_zeroes() {
        let conn = Connection::open_in_memory().unwrap();
        init_db_with_conn(&conn).unwrap();

        let stats = get_ip_stats_with_conn(&conn).unwrap();
        assert_eq!(stats.total_requests, 0);
        assert_eq!(stats.unique_ips, 0);
        assert_eq!(stats.blocked_count, 0);
        assert_eq!(stats.today_requests, 0);
        assert_eq!(stats.blacklist_count, 0);
        assert_eq!(stats.whitelist_count, 0);
    }

    #[test]
    fn test_ip_access_log_search_parameterized_blocks_sqli_and_escapes_wildcards() {
        let conn = Connection::open_in_memory().unwrap();
        init_db_with_conn(&conn).unwrap();

        let now = chrono::Utc::now().timestamp();
        conn.execute(
            "INSERT INTO ip_access_logs (id, client_ip, timestamp, method, path, status, duration, blocked, block_reason)
             VALUES (?1, ?2, ?3, 'GET', '/v1/models', 200, 12, 0, NULL)",
            params!["log-1", "10.0.0.1", now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ip_access_logs (id, client_ip, timestamp, method, path, status, duration, blocked, block_reason)
             VALUES (?1, ?2, ?3, 'POST', '/v1/chat/completions', 403, 5, 1, 'blacklisted')",
            params!["log-2", "192.168.1.5", now],
        )
        .unwrap();

        // SQL injection payload must be treated as a literal filter string, not executed
        let sqli_logs =
            get_ip_access_logs_with_conn(&conn, 10, 0, Some("' OR '1'='1"), true).unwrap();
        assert!(sqli_logs.is_empty());
        assert_eq!(
            get_ip_access_logs_count_with_conn(&conn, Some("' OR '1'='1"), true).unwrap(),
            0
        );

        // LIKE wildcards must be escaped and match only literal characters
        assert_eq!(
            get_ip_access_logs_count_with_conn(&conn, Some("%"), false).unwrap(),
            0
        );
        assert_eq!(
            get_ip_access_logs_count_with_conn(&conn, Some("_"), false).unwrap(),
            0
        );

        // Normal substring search still matches expected blocked record
        let matched = get_ip_access_logs_with_conn(&conn, 10, 0, Some("192.168"), true).unwrap();
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].client_ip, "192.168.1.5");
        assert_eq!(
            get_ip_access_logs_count_with_conn(&conn, Some("192.168"), true).unwrap(),
            1
        );
    }
}
