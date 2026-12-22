//! 日志辅助 + 敏感信息脱敏（AC-40）。
//!
//! 规则：credential / cookie **禁止**写入日志
//! （`bilibili_site.dart:598` 的 `CoreLog.i(cookieStr)` 行为在 Rust 侧**不得**复刻）。
//! 本模块提供安全的日志入口，凡是与凭证相关的日志一律走 [`redact_secret`] / [`presence`]。

/// 将敏感串替换为不含明文的占位符（保留长度摘要，便于排障）。
///
/// ```
/// # use slive_core::logging::redact_secret;
/// assert_eq!(redact_secret(""), "<empty>");
/// assert_eq!(redact_secret("SESSDATA=abc"), "<redacted:12>");
/// ```
pub fn redact_secret(value: &str) -> String {
    if value.is_empty() {
        "<empty>".to_string()
    } else {
        format!("<redacted:{}>", value.len())
    }
}

/// 描述凭证是否存在，不含任何明文。
pub fn presence(value: &str) -> &'static str {
    if value.is_empty() {
        "absent"
    } else {
        "present"
    }
}

/// 记录一次凭证注入动作（**只记录存在性，不记录明文**）。
pub fn log_credential_injected(kind: &str, value: &str) {
    log::debug!("注入 {kind}: {}", presence(value));
}

/// 剥离 URL 中的 userinfo 与敏感查询参数，防止错误日志泄露令牌或代理账密。
pub fn redact_url(raw: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(raw) else {
        return "<invalid-url>".to_string();
    };
    if !url.username().is_empty() || url.password().is_some() {
        let _ = url.set_username("REDACTED");
        let _ = url.set_password(None);
    }
    let has_query = url.query().is_some();
    if has_query {
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .map(|(k, v)| {
                let lower = k.to_ascii_lowercase();
                let sensitive = lower.contains("token")
                    || lower.contains("secret")
                    || lower.contains("sign")
                    || lower.contains("key")
                    || lower.contains("auth")
                    || lower.contains("cookie")
                    || lower.contains("sessdata")
                    || lower.contains("visitor_st")
                    || lower.contains("ticket")
                    || lower.contains("ltp0")
                    || lower.contains("dy_did")
                    || lower.contains("password");
                if sensitive {
                    (k.into_owned(), "REDACTED".to_string())
                } else {
                    (k.into_owned(), v.into_owned())
                }
            })
            .collect();
        url.query_pairs_mut().clear().extend_pairs(pairs);
    }
    url.into()
}

/// 仅提取 `reqwest::Error` 的类别与脱敏 URL，避免默认 Display 带出完整 query token。
pub fn sanitize_reqwest_error(err: &reqwest::Error) -> String {
    let kind = if err.is_timeout() {
        "timeout"
    } else if err.is_connect() {
        "connect"
    } else if err.is_redirect() {
        "redirect"
    } else if err.is_decode() {
        "decode"
    } else if err.is_body() {
        "body"
    } else if err.is_status() {
        "status"
    } else {
        "request"
    };
    match (err.status(), err.url()) {
        (Some(status), Some(url)) => format!("{kind} ({status}) {}", redact_url(url.as_str())),
        (None, Some(url)) => format!("{kind}: {}", redact_url(url.as_str())),
        (Some(status), None) => format!("{kind} ({status})"),
        (None, None) => kind.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_never_leaks_plaintext() {
        let secret = "SESSDATA=deadbeef";
        let masked = redact_secret(secret);
        assert!(
            !masked.contains("SESSDATA"),
            "脱敏结果不得含明文，实际 {masked}"
        );
    }

    #[test]
    fn redact_url_strips_tokens_and_userinfo() {
        let raw = "https://user:pass@example.com/api?acfun.api.visitor_st=abc&key=xyz&room=123";
        let safe = redact_url(raw);
        assert!(!safe.contains("pass"));
        assert!(!safe.contains("abc"));
        assert!(!safe.contains("xyz"));
        assert!(safe.contains("room=123"));
    }
}
