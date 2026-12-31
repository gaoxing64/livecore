//! 运行时 HTTP 代理配置中心与纯函数绕过判定器。
//!
//! 职责边界：
//! - 统一管理运行期代理配置（URL + 绕过列表），支持通过 [`set_proxy_config`] 热切换，
//!   并以单调递增的 [`generation`] 通知 `http` 模块重建共享 `reqwest::Client`；
//! - 未显式调用 [`set_proxy_config`] 时回退读取环境变量 `SLIVE_PROXY_URL`，保持 CLI 向后兼容；
//! - **不做海外/国内域名分流**：分流由代理软件规则组负责；本模块仅保证回环、
//!   局域网私网、链路本地与显式绕过规则始终直连。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

use base64::Engine as _;
use once_cell::sync::Lazy;

use crate::error::SliveError;

/// 运行期代理配置。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProxyConfig {
    /// 上游 HTTP/HTTPS 代理 URL（`None` 表示直连）。
    pub url: Option<String>,
    /// 额外绕过代理（直连）的主机或通配符列表。
    pub bypass_hosts: Vec<String>,
}

/// 供 `slive-host` 建连 HTTP CONNECT 隧道使用的解析后代理端点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpProxyEndpoint {
    /// 协议（`http` 或 `https`）。
    pub scheme: String,
    /// 连接用主机名或 IPv4/未带方括号的 IPv6 字面量。
    pub host: String,
    /// 端口。
    pub port: u16,
    /// 可选 `Proxy-Authorization` 请求头值（如 `Basic ...`）。
    pub auth_header: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct ProxyRuntime {
    explicit: bool,
    config: ProxyConfig,
    parsed_url: Option<reqwest::Url>,
}

static RUNTIME: Lazy<RwLock<ProxyRuntime>> = Lazy::new(|| RwLock::new(ProxyRuntime::default()));
static GENERATION: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
pub(crate) static TEST_MUTEX: Lazy<tokio::sync::Mutex<()>> = Lazy::new(|| tokio::sync::Mutex::new(()));

/// 当前代理配置代数（每次成功 [`set_proxy_config`] 自增）。
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// 校验并设置全局运行期代理配置；成功后自增 [`generation`]。
///
/// 传 `url: None` 或空白字符串表示切换为直连（且不再回退 `SLIVE_PROXY_URL`）。
pub fn set_proxy_config(config: ProxyConfig) -> Result<(), SliveError> {
    let trimmed_url = config
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let parsed_url = match trimmed_url.as_deref() {
        Some(raw) => Some(validate_proxy_url(raw)?),
        None => None,
    };

    let bypass_hosts: Vec<String> = config
        .bypass_hosts
        .into_iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect();

    let mut guard = RUNTIME.write().unwrap_or_else(|e| e.into_inner());
    guard.explicit = true;
    guard.config = ProxyConfig {
        url: trimmed_url,
        bypass_hosts,
    };
    guard.parsed_url = parsed_url;
    GENERATION.fetch_add(1, Ordering::Release);
    Ok(())
}

/// 恢复未显式配置状态（主要供测试清理使用）。
#[cfg(test)]
pub(crate) fn reset_proxy_config_for_test() {
    let mut guard = RUNTIME.write().unwrap_or_else(|e| e.into_inner());
    *guard = ProxyRuntime::default();
    GENERATION.fetch_add(1, Ordering::Release);
}

/// 读取当前生效的代理配置（未显式设置时回退读取 `SLIVE_PROXY_URL` 环境变量）。
pub fn effective_proxy_config() -> ProxyConfig {
    let guard = RUNTIME.read().unwrap_or_else(|e| e.into_inner());
    if guard.explicit {
        return guard.config.clone();
    }
    drop(guard);
    match env_proxy_url() {
        Some((raw, _)) => ProxyConfig {
            url: Some(raw),
            bypass_hosts: Vec::new(),
        },
        None => ProxyConfig::default(),
    }
}

/// 校验代理 URL：仅接受合法 `http://` 或 `https://` 且包含有效 host。
pub fn validate_proxy_url(raw: &str) -> Result<reqwest::Url, SliveError> {
    let url = reqwest::Url::parse(raw).map_err(|e| {
        SliveError::invalid_input(format!(
            "非法代理 URL({}): {e}",
            crate::logging::redact_url(raw)
        ))
    })?;
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(SliveError::invalid_input(format!(
            "不支持的代理协议({scheme})，仅支持 http 或 https"
        )));
    }
    if url.host_str().map(str::is_empty).unwrap_or(true) {
        return Err(SliveError::invalid_input("代理 URL 缺少有效主机地址"));
    }
    if url.port_or_known_default().is_none() {
        return Err(SliveError::invalid_input("代理 URL 缺少有效端口"));
    }
    Ok(url)
}

fn env_proxy_url() -> Option<(String, reqwest::Url)> {
    let raw = std::env::var("SLIVE_PROXY_URL").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match validate_proxy_url(trimmed) {
        Ok(url) => Some((trimmed.to_string(), url)),
        Err(_) => {
            log::warn!("忽略非法 SLIVE_PROXY_URL");
            None
        }
    }
}

/// 针对已解析目标 URL 判定应使用的代理（`None` 表示直连）。
pub fn resolve_proxy_for_parsed_url(target: &reqwest::Url) -> Option<reqwest::Url> {
    let (proxy_url, bypass_hosts) = {
        let guard = RUNTIME.read().unwrap_or_else(|e| e.into_inner());
        if guard.explicit {
            (guard.parsed_url.clone()?, guard.config.bypass_hosts.clone())
        } else {
            drop(guard);
            let (_, url) = env_proxy_url()?;
            (url, Vec::new())
        }
    };

    let host = target.host_str()?;
    if should_bypass_host(host, &bypass_hosts) {
        return None;
    }
    Some(proxy_url)
}

/// 针对字符串形式目标 URL 判定应使用的代理（`None` 表示直连）。
pub fn resolve_proxy_for_url(target: &str) -> Option<reqwest::Url> {
    let parsed = reqwest::Url::parse(target).ok()?;
    resolve_proxy_for_parsed_url(&parsed)
}

/// 针对目标主机名判定应使用的 HTTP 代理端点（供 `slive-host` 建 CONNECT 隧道）。
pub fn resolve_http_proxy_endpoint_for_host(target_host: &str) -> Option<HttpProxyEndpoint> {
    let (proxy_url, bypass_hosts) = {
        let guard = RUNTIME.read().unwrap_or_else(|e| e.into_inner());
        if guard.explicit {
            (guard.parsed_url.clone()?, guard.config.bypass_hosts.clone())
        } else {
            drop(guard);
            let (_, url) = env_proxy_url()?;
            (url, Vec::new())
        }
    };

    if should_bypass_host(target_host, &bypass_hosts) {
        return None;
    }

    let raw_host = proxy_url.host_str()?;
    let host = raw_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = proxy_url.port_or_known_default()?;
    let auth_header = build_proxy_auth_header(&proxy_url);
    Some(HttpProxyEndpoint {
        scheme: proxy_url.scheme().to_string(),
        host,
        port,
        auth_header,
    })
}

/// 构造 `Proxy-Authorization: Basic ...` 头值（URL 内含用户名或密码时返回 `Some`）。
pub fn build_proxy_auth_header(proxy_url: &reqwest::Url) -> Option<String> {
    let username = proxy_url.username();
    let password = proxy_url.password();
    if username.is_empty() && password.is_none() {
        return None;
    }
    let decoded_user = percent_decode_utf8(username);
    let decoded_pass = percent_decode_utf8(password.unwrap_or(""));
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(format!("{decoded_user}:{decoded_pass}"));
    Some(format!("Basic {encoded}"))
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn should_bypass_host(host: &str, bypass_hosts: &[String]) -> bool {
    if is_always_direct_host(host) {
        return true;
    }
    bypass_hosts
        .iter()
        .any(|pattern| matches_host_pattern(host, pattern))
}

fn normalize_host(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// 判定是否为始终直连的回环、私网、链路本地或 mDNS 本地域名。
pub fn is_always_direct_host(raw_host: &str) -> bool {
    let host = normalize_host(raw_host);
    if host.is_empty() {
        return true;
    }
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => is_direct_ipv4(v4),
            IpAddr::V6(v6) => is_direct_ipv6(v6),
        };
    }
    false
}

fn is_direct_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || octets[0] == 100 && (64..=127).contains(&octets[1]) // CGNAT 100.64/10
}

fn is_direct_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_direct_ipv4(v4);
    }
    let seg0 = ip.segments()[0];
    ip.is_loopback()
        || ip.is_unspecified()
        || (seg0 & 0xfe00) == 0xfc00 // ULA fc00::/7
        || (seg0 & 0xffc0) == 0xfe80 // link-local fe80::/10
}

/// 匹配绕过规则（支持精确域名、`.domain` / `*.domain`、`<local>` 与前导 IP 通配）。
pub fn matches_host_pattern(raw_host: &str, raw_pattern: &str) -> bool {
    let host = normalize_host(raw_host);
    let mut pattern = raw_pattern.trim().to_ascii_lowercase();
    if host.is_empty() || pattern.is_empty() {
        return false;
    }
    if pattern == "*" {
        return true;
    }
    if pattern == "<local>" {
        return !host.contains('.');
    }
    // 剥离可选 scheme 与路径
    if let Some((_, rest)) = pattern.split_once("://") {
        pattern = rest.to_string();
    }
    if let Some((authority, _)) = pattern.split_once('/') {
        pattern = authority.to_string();
    }
    // 剥离非 IPv6 的 :port
    if !pattern.starts_with('[') {
        if let Some((h, port)) = pattern.rsplit_once(':') {
            if port.chars().all(|c| c.is_ascii_digit()) && !h.contains(':') {
                pattern = h.to_string();
            }
        }
    }
    pattern = normalize_host(&pattern);
    if pattern.is_empty() {
        return false;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return host.starts_with(prefix);
    }
    if let Some(suffix) = pattern.strip_prefix("*.") {
        return host == suffix || host.ends_with(&format!(".{suffix}"));
    }
    if let Some(suffix) = pattern.strip_prefix('.') {
        return host == suffix || host.ends_with(&format!(".{suffix}"));
    }
    host == pattern
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn always_direct_matches_loopback_and_private_ranges() {
        for host in [
            "localhost",
            "sub.localhost",
            "127.0.0.1",
            "127.5.6.7",
            "::1",
            "[::1]",
            "10.0.0.1",
            "172.16.1.2",
            "172.31.255.254",
            "192.168.1.100",
            "169.254.1.5",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "printer.local",
            "::ffff:127.0.0.1",
            "::ffff:192.168.1.1",
        ] {
            assert!(is_always_direct_host(host), "{host} 必须始终直连");
        }
        for host in [
            "gql.twitch.tv",
            "1.1.1.1",
            "172.15.255.255",
            "172.32.0.1",
            "live.bilibili.com",
        ] {
            assert!(!is_always_direct_host(host), "{host} 不应被判定为恒直连");
        }
    }

    #[test]
    fn pattern_matching_supports_exact_wildcard_local_and_ip_prefix() {
        assert!(matches_host_pattern("api.example.com", "api.example.com"));
        assert!(matches_host_pattern("sub.example.com", "*.example.com"));
        assert!(matches_host_pattern("example.com", "*.example.com"));
        assert!(matches_host_pattern("sub.example.com", ".example.com"));
        assert!(matches_host_pattern("example.com", ".example.com"));
        assert!(!matches_host_pattern("notexample.com", "*.example.com"));
        assert!(matches_host_pattern("intranet", "<local>"));
        assert!(!matches_host_pattern("gql.twitch.tv", "<local>"));
        assert!(matches_host_pattern("192.168.10.5", "192.168.*"));
        assert!(!matches_host_pattern("www.bilibili.com", "bilibili.com"));
        assert!(matches_host_pattern("www.bilibili.com", "*.bilibili.com:443"));
    }

    #[test]
    fn validate_proxy_url_accepts_http_https_and_rejects_others() {
        assert!(validate_proxy_url("http://127.0.0.1:7897").is_ok());
        assert!(validate_proxy_url("https://proxy.example.com:8443").is_ok());
        assert!(validate_proxy_url("socks5://127.0.0.1:7897").is_err());
        assert!(validate_proxy_url("ftp://127.0.0.1:21").is_err());
        assert!(validate_proxy_url("http://").is_err());
        assert!(validate_proxy_url("not-a-url").is_err());
    }

    #[test]
    fn proxy_auth_header_percent_decodes_credentials() {
        let url = reqwest::Url::parse("http://my%20user:p%40ss%3Aw0rd@127.0.0.1:7897").unwrap();
        let header = build_proxy_auth_header(&url).expect("应生成认证头");
        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("my user:p@ss:w0rd")
        );
        assert_eq!(header, expected);
    }

    #[test]
    fn runtime_config_overrides_env_and_respects_bypass() {
        let _guard = TEST_MUTEX.blocking_lock();
        std::env::set_var("SLIVE_PROXY_URL", "http://127.0.0.1:10808");
        reset_proxy_config_for_test();

        assert_eq!(
            effective_proxy_config().url.as_deref(),
            Some("http://127.0.0.1:10808")
        );
        assert!(resolve_proxy_for_url("https://gql.twitch.tv/gql").is_some());
        assert!(resolve_proxy_for_url("http://127.0.0.1:8080/local").is_none());

        let before = generation();
        set_proxy_config(ProxyConfig {
            url: Some("http://127.0.0.1:7897".to_string()),
            bypass_hosts: vec!["*.bilibili.com".to_string()],
        })
        .expect("合法代理应生效");
        assert!(generation() > before);
        assert_eq!(
            resolve_proxy_for_url("https://gql.twitch.tv/gql")
                .unwrap()
                .port(),
            Some(7897)
        );
        assert!(resolve_proxy_for_url("https://api.live.bilibili.com/room").is_none());

        // 显式置空应直连，且不再回退环境变量
        set_proxy_config(ProxyConfig::default()).expect("清空代理应成功");
        assert!(resolve_proxy_for_url("https://gql.twitch.tv/gql").is_none());

        reset_proxy_config_for_test();
        std::env::remove_var("SLIVE_PROXY_URL");
    }
}
