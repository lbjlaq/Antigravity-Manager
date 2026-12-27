// CORS 中间件
use axum::http::{HeaderValue, Method};
use tower_http::cors::{AllowOrigin, CorsLayer};

fn is_allowed_origin_with_extra(origin: &str, extra_origins: Option<&str>) -> bool {
    let lower = origin.trim().trim_end_matches('/').to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }

    // Always allow Tauri desktop webview origins
    if matches!(
        lower.as_str(),
        "tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost"
    ) {
        return true;
    }

    // Allow explicitly configured origins from ABV_CORS_ORIGINS (comma-separated)
    if let Some(extra) = extra_origins {
        if extra
            .split(',')
            .map(|s| s.trim().trim_end_matches('/').to_ascii_lowercase())
            .any(|allowed| !allowed.is_empty() && allowed == lower)
        {
            return true;
        }
    }

    // Allow same-machine loopback origins (Vite dev server, local Web UI)
    if let Ok(parsed) = url::Url::parse(&lower) {
        if matches!(parsed.scheme(), "http" | "https") {
            if let Some(host) = parsed.host_str() {
                return matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]");
            }
        }
    }

    false
}

fn is_allowed_origin(origin: &HeaderValue) -> bool {
    let Ok(origin_str) = origin.to_str() else {
        return false;
    };
    let extra = std::env::var("ABV_CORS_ORIGINS").ok();
    is_allowed_origin_with_extra(origin_str, extra.as_deref())
}

/// 创建 CORS layer（默认仅允许本机/Tauri 来源，可通过 `ABV_CORS_ORIGINS` 环境变量扩展）
pub fn cors_layer() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|origin, _| {
            is_allowed_origin(origin)
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::HEAD,
            Method::OPTIONS,
            Method::PATCH,
        ])
        .allow_headers(tower_http::cors::Any)
        .allow_credentials(false)
        .max_age(std::time::Duration::from_secs(3600))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cors_layer_creation() {
        let _layer = cors_layer();
    }

    #[test]
    fn test_allows_tauri_and_loopback_origins() {
        for origin in [
            "tauri://localhost",
            "http://tauri.localhost",
            "https://tauri.localhost",
            "http://localhost:1420",
            "http://127.0.0.1:8045",
            "https://localhost",
            "http://[::1]:8045",
        ] {
            assert!(
                is_allowed_origin_with_extra(origin, None),
                "expected allowed: {origin}"
            );
        }
    }

    #[test]
    fn test_rejects_unlisted_remote_origins() {
        for origin in [
            "",
            "https://evil.example",
            "http://localhost.evil.example",
            "http://127.0.0.1.nip.io:8045",
            "ftp://localhost:8045",
            "null",
        ] {
            assert!(
                !is_allowed_origin_with_extra(origin, None),
                "expected rejected: {origin}"
            );
        }
    }

    #[test]
    fn test_allows_configured_extra_origins() {
        let extra = "https://panel.example.com/, https://admin.internal:8443";
        assert!(is_allowed_origin_with_extra(
            "https://panel.example.com",
            Some(extra)
        ));
        assert!(is_allowed_origin_with_extra(
            "HTTPS://ADMIN.INTERNAL:8443/",
            Some(extra)
        ));
        assert!(!is_allowed_origin_with_extra(
            "https://other.example.com",
            Some(extra)
        ));
        assert!(!is_allowed_origin_with_extra(
            "https://panel.example.com.evil.test",
            Some(extra)
        ));
    }
}
