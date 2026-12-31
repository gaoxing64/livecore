//! HTTP CONNECT 隧道建连器（供 `ws.rs` 与 `tcp.rs` 共用）。
//!
//! 特点：
//! - 15 秒连接与握手超时；
//! - 向代理发送 `CONNECT <host>:<port> HTTP/1.1`（保留原始域名以实现远程 DNS 与代理域名规则匹配）；
//! - 支持可选 `Proxy-Authorization: Basic ...`；
//! - 逐字节读取响应头（上限 16 KiB），杜绝过度读取吞掉后续 TLS/TCP 首包；
//! - 错误信息不含代理用户名或密码。

use std::time::Duration;

use slive_core::error::SliveError;
use slive_core::proxy::HttpProxyEndpoint;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TUNNEL_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_HEADER_BYTES: usize = 16 * 1024;

#[cfg(test)]
pub(crate) static TEST_MUTEX: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 通过 HTTP 代理建立到 `target_host:target_port` 的 TCP 隧道。
pub async fn connect_via_http_proxy(
    endpoint: &HttpProxyEndpoint,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, SliveError> {
    if endpoint.scheme != "http" {
        return Err(SliveError::invalid_input(format!(
            "WebSocket/TCP 隧道暂不支持 {} 代理，请使用 HTTP 代理",
            endpoint.scheme
        )));
    }
    if target_host.trim().is_empty() || target_port == 0 {
        return Err(SliveError::invalid_input("代理隧道目标地址非法"));
    }

    let authority = format_authority(target_host, target_port);
    tokio::time::timeout(TUNNEL_TIMEOUT, async {
        let mut stream = TcpStream::connect((endpoint.host.as_str(), endpoint.port))
            .await
            .map_err(|e| {
                SliveError::network(format!(
                    "连接代理服务器 {}:{} 失败: {e}",
                    endpoint.host, endpoint.port
                ))
            })?;

        let mut req = format!(
            "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: keep-alive\r\n"
        );
        if let Some(auth) = &endpoint.auth_header {
            req.push_str("Proxy-Authorization: ");
            req.push_str(auth);
            req.push_str("\r\n");
        }
        req.push_str("\r\n");

        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| SliveError::network(format!("发送代理 CONNECT 请求失败: {e}")))?;
        stream
            .flush()
            .await
            .map_err(|e| SliveError::network(format!("刷新代理 CONNECT 请求失败: {e}")))?;

        let headers = read_response_headers(&mut stream).await?;
        let status = parse_status_code(&headers)?;
        if status != 200 {
            return Err(SliveError::network(format!(
                "代理服务器拒绝 CONNECT 隧道（HTTP {status}）"
            )));
        }
        Ok(stream)
    })
    .await
    .map_err(|_| SliveError::network("代理 CONNECT 隧道握手超时"))?
}

fn format_authority(host: &str, port: u16) -> String {
    let bare = host.trim().trim_start_matches('[').trim_end_matches(']');
    if bare.contains(':') {
        format!("[{bare}]:{port}")
    } else {
        format!("{bare}:{port}")
    }
}

/// 逐字节读取 HTTP 响应头直到 `\r\n\r\n`，避免把隧道后的首个数据字节读走。
async fn read_response_headers(stream: &mut TcpStream) -> Result<String, SliveError> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(SliveError::network("代理 CONNECT 响应头超出上限"));
        }
        let n = stream
            .read(&mut byte)
            .await
            .map_err(|e| SliveError::network(format!("读取代理 CONNECT 响应失败: {e}")))?;
        if n == 0 {
            return Err(SliveError::network("代理服务器在 CONNECT 握手期间断开连接"));
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn parse_status_code(headers: &str) -> Result<u16, SliveError> {
    let status_line = headers
        .lines()
        .next()
        .ok_or_else(|| SliveError::network("代理 CONNECT 响应为空"))?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        return Err(SliveError::network("代理 CONNECT 响应格式非法"));
    }
    let code_str = parts
        .next()
        .ok_or_else(|| SliveError::network("代理 CONNECT 响应缺少状态码"))?;
    code_str
        .parse::<u16>()
        .map_err(|_| SliveError::network("代理 CONNECT 响应状态码非法"))
}

/// 从 `host:port` 或 `[ipv6]:port` 拆分主机与端口。
pub fn split_host_port(addr: &str) -> Result<(String, u16), SliveError> {
    let trimmed = addr.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| SliveError::invalid_input(format!("非法地址: {addr}")))?;
        let port_str = tail
            .strip_prefix(':')
            .ok_or_else(|| SliveError::invalid_input(format!("缺少端口: {addr}")))?;
        let port = port_str
            .parse::<u16>()
            .map_err(|_| SliveError::invalid_input(format!("非法端口: {addr}")))?;
        return Ok((host.to_string(), port));
    }
    let (host, port_str) = trimmed
        .rsplit_once(':')
        .ok_or_else(|| SliveError::invalid_input(format!("缺少端口: {addr}")))?;
    let port = port_str
        .parse::<u16>()
        .map_err(|_| SliveError::invalid_input(format!("非法端口: {addr}")))?;
    Ok((host.to_string(), port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    async fn spawn_mock_connect_proxy(
        target_addr: std::net::SocketAddr,
        expected_auth: Option<&'static str>,
        reject_status: Option<u16>,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.expect("accept client");
            let mut req_buf = Vec::new();
            let mut b = [0u8; 1];
            while !req_buf.ends_with(b"\r\n\r\n") {
                client.read_exact(&mut b).await.expect("read req");
                req_buf.push(b[0]);
            }
            let req = String::from_utf8_lossy(&req_buf).into_owned();
            if let Some(status) = reject_status {
                let resp = format!("HTTP/1.1 {status} Rejected\r\nContent-Length: 0\r\n\r\n");
                let _ = client.write_all(resp.as_bytes()).await;
                return req;
            }
            if let Some(auth) = expected_auth {
                let ok = req
                    .lines()
                    .any(|line| line.eq_ignore_ascii_case(&format!("Proxy-Authorization: {auth}")));
                if !ok {
                    let _ = client
                        .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                        .await;
                    return req;
                }
            }
            let mut upstream = TcpStream::connect(target_addr)
                .await
                .expect("connect upstream");
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .expect("write 200");
            let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            req
        });
        (addr, handle)
    }

    #[test]
    fn split_host_port_handles_ipv4_domain_and_ipv6() {
        assert_eq!(
            split_host_port("danmuproxy.douyu.com:8601").unwrap(),
            ("danmuproxy.douyu.com".to_string(), 8601)
        );
        assert_eq!(
            split_host_port("127.0.0.1:7897").unwrap(),
            ("127.0.0.1".to_string(), 7897)
        );
        assert_eq!(
            split_host_port("[::1]:8601").unwrap(),
            ("::1".to_string(), 8601)
        );
    }

    #[tokio::test]
    async fn connect_tunnel_supports_auth_and_preserves_target_hostname() {
        let target = TcpListener::bind("127.0.0.1:0").await.expect("bind target");
        let target_addr = target.local_addr().expect("target addr");
        let echo = tokio::spawn(async move {
            let (mut s, _) = target.accept().await.expect("accept");
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).await.expect("read ping");
            assert_eq!(&buf, b"ping");
            s.write_all(b"pong").await.expect("write pong");
        });

        let (proxy_addr, proxy_task) =
            spawn_mock_connect_proxy(target_addr, Some("Basic dXNlcjpwYXNz"), None).await;
        let endpoint = HttpProxyEndpoint {
            scheme: "http".to_string(),
            host: "127.0.0.1".to_string(),
            port: proxy_addr.port(),
            auth_header: Some("Basic dXNlcjpwYXNz".to_string()),
        };

        let mut stream = connect_via_http_proxy(&endpoint, "irc-ws.chat.twitch.tv", 443)
            .await
            .expect("tunnel ok");
        stream.write_all(b"ping").await.expect("write ping");
        let mut resp = [0u8; 4];
        stream.read_exact(&mut resp).await.expect("read pong");
        assert_eq!(&resp, b"pong");
        drop(stream);

        echo.await.expect("echo");
        let req = proxy_task.await.expect("proxy");
        assert!(req.starts_with("CONNECT irc-ws.chat.twitch.tv:443 HTTP/1.1"));
    }

    #[tokio::test]
    async fn connect_tunnel_rejects_407_and_502_without_leaking_credentials() {
        for status in [407u16, 502u16] {
            let dummy = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let (proxy_addr, proxy_task) =
                spawn_mock_connect_proxy(dummy.local_addr().unwrap(), None, Some(status)).await;
            let endpoint = HttpProxyEndpoint {
                scheme: "http".to_string(),
                host: "127.0.0.1".to_string(),
                port: proxy_addr.port(),
                auth_header: Some("Basic c2VjcmV0OnBhc3M=".to_string()),
            };
            let err = connect_via_http_proxy(&endpoint, "irc-ws.chat.twitch.tv", 443)
                .await
                .expect_err("should fail");
            let msg = err.to_string();
            assert!(msg.contains(&status.to_string()), "应含状态码: {msg}");
            assert!(!msg.contains("c2VjcmV0"), "错误不得泄露凭据: {msg}");
            let _ = proxy_task.await;
        }
    }
}
