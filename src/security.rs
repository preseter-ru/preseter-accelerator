use crate::protocol::TOKEN_HEADER;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};

pub fn is_allowed_origin(origin: &str) -> bool {
    matches!(
        origin,
        "https://preseter.ru"
            | "https://www.preseter.ru"
            | "http://localhost:5173"
            | "http://127.0.0.1:5173"
    )
}

pub fn sanitize_blob_content_type(raw: Option<&str>) -> String {
    let ct = raw
        .unwrap_or("application/octet-stream")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match ct.as_str() {
        "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "image/avif" | "image/bmp" => ct,
        _ => "application/octet-stream".to_string(),
    }
}

pub fn apply_security_headers(headers: &mut HeaderMap, origin: Option<&str>) {
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("cross-origin"),
    );
    headers.insert(
        HeaderName::from_static("vary"),
        HeaderValue::from_static("Origin"),
    );
    if let Some(orig) = origin {
        if is_allowed_origin(orig) {
            if let Ok(val) = HeaderValue::from_str(orig) {
                headers.insert(HeaderName::from_static("access-control-allow-origin"), val);
            }
            headers.insert(
                HeaderName::from_static("access-control-allow-private-network"),
                HeaderValue::from_static("true"),
            );
            headers.insert(
                HeaderName::from_static("access-control-allow-methods"),
                HeaderValue::from_static("GET, POST, PATCH, DELETE, OPTIONS"),
            );
            headers.insert(
                HeaderName::from_static("access-control-allow-headers"),
                HeaderValue::from_static(
                    "Content-Type, X-Preseter-Agent-Token, X-Preseter-Lease, Cache-Control",
                ),
            );
            headers.insert(
                HeaderName::from_static("access-control-max-age"),
                HeaderValue::from_static("600"),
            );
        }
    }
}

pub fn check_origin(headers: &HeaderMap) -> Result<Option<String>, Response> {
    if let Some(raw) = headers.get("origin") {
        let origin = raw.to_str().unwrap_or("");
        if !is_allowed_origin(origin) {
            return Err((StatusCode::FORBIDDEN, "Origin not allowed").into_response());
        }
        return Ok(Some(origin.to_string()));
    }
    Ok(None)
}

pub fn verify_token(headers: &HeaderMap, expected: Option<&str>) -> Result<(), Response> {
    let Some(expected_token) = expected else {
        return Err((StatusCode::UNAUTHORIZED, "Agent is not paired yet").into_response());
    };
    let provided = headers
        .get(TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if provided.is_empty() || !constant_time_eq(provided.as_bytes(), expected_token.as_bytes()) {
        return Err((StatusCode::UNAUTHORIZED, "Invalid agent token").into_response());
    }
    Ok(())
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn is_valid_model_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 96
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
}

pub fn is_valid_rel_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.starts_with('\\')
        && !path.contains("..")
        && !path.contains(':')
        && path.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-')
        })
}

pub fn is_valid_repo_id(repo_id: &str) -> bool {
    let mut parts = repo_id.split('/');
    let Some(org) = parts.next() else {
        return false;
    };
    let Some(repo) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let ok_seg = |s: &str| {
        !s.is_empty()
            && s.len() <= 120
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    ok_seg(org) && ok_seg(repo)
}

/// Strict domain allowlist for model downloads so the local agent can never be
/// abused as an arbitrary file downloader.
pub fn is_allowed_download_url(url: &str, configured_bases: &[String]) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let scheme = parsed.scheme();
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_lower = host.to_lowercase();

    // Local dev mirror allowed only on loopback
    if scheme == "http" && matches!(host_lower.as_str(), "localhost" | "127.0.0.1") {
        return true;
    }
    if scheme != "https" {
        return false;
    }

    if host_lower == "preseter.ru"
        || host_lower.ends_with(".preseter.ru")
        || host_lower == "huggingface.co"
        || host_lower.ends_with(".huggingface.co")
        || host_lower.ends_with(".hf.co")
        || host_lower == "hf-mirror.com"
        || host_lower.ends_with(".hf-mirror.com")
    {
        return true;
    }

    for base in configured_bases {
        if let Ok(base_url) = reqwest::Url::parse(base) {
            if base_url.scheme() == "https" {
                if let Some(base_host) = base_url.host_str() {
                    if base_host.eq_ignore_ascii_case(&host_lower) {
                        return true;
                    }
                }
            }
        }
    }

    false
}

pub fn handle_preflight(headers: &HeaderMap, method: &Method) -> Option<Response> {
    if method != Method::OPTIONS {
        return None;
    }
    let origin = headers.get("origin").and_then(|v| v.to_str().ok());
    if let Some(orig) = origin {
        if !is_allowed_origin(orig) {
            return Some((StatusCode::FORBIDDEN, "Origin not allowed").into_response());
        }
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    apply_security_headers(resp.headers_mut(), origin);
    Some(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_allowlist_blocks_site_and_spoofed_domains() {
        assert!(is_allowed_origin("https://preseter.ru"));
        assert!(is_allowed_origin("https://www.preseter.ru"));
        assert!(is_allowed_origin("http://localhost:5173"));
        assert!(is_allowed_origin("http://127.0.0.1:5173"));

        assert!(!is_allowed_origin("http://localhost:4321"));
        assert!(!is_allowed_origin("https://preseter.ru.evil.com"));
        assert!(!is_allowed_origin("http://preseter.ru"));
        assert!(!is_allowed_origin("null"));
    }

    #[test]
    fn validates_keys_paths_and_repo_ids() {
        assert!(is_valid_model_key("birefnet-lite-fp16"));
        assert!(!is_valid_model_key("../etc"));
        assert!(!is_valid_model_key("UpperCase"));
        assert!(!is_valid_model_key(""));

        assert!(is_valid_rel_path("onnx/model_fp16.onnx"));
        assert!(!is_valid_rel_path("../secret.onnx"));
        assert!(!is_valid_rel_path("/etc/passwd"));
        assert!(!is_valid_rel_path("C:\\Windows\\foo"));

        assert!(is_valid_repo_id("onnx-community/ormbg-ONNX"));
        assert!(!is_valid_repo_id("only-one"));
        assert!(!is_valid_repo_id("a/b/c"));
    }

    #[test]
    fn download_url_allowlist_rejects_arbitrary_hosts() {
        assert!(is_allowed_download_url(
            "https://huggingface.co/onnx-community/ormbg-ONNX/resolve/main/onnx/model.onnx",
            &[]
        ));
        assert!(is_allowed_download_url("https://models.preseter.ru/a.onnx", &[]));
        assert!(is_allowed_download_url("http://127.0.0.1:8787/model.onnx", &[]));
        assert!(!is_allowed_download_url("http://huggingface.co/model.onnx", &[]));
        assert!(!is_allowed_download_url("https://evil.example/payload.exe", &[]));
    }

    #[test]
    fn constant_time_eq_works() {
        assert!(constant_time_eq(b"secret123", b"secret123"));
        assert!(!constant_time_eq(b"secret123", b"secret124"));
        assert!(!constant_time_eq(b"short", b"longer"));
    }
}
