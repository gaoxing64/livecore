//! 生产 WS 帧源：包装 tokio-tungstenite。
//!
//! 与 FRB 桥层的实现同口径，但**不依赖 flutter_rust_bridge** —— 这正是
//! `slive-core` 零 FRB 依赖带来的可移植性：CLI / Tauri 可各自装配连接。
//!
//! 两种帧源：
//! - [`connect_binary`]：二进制帧（B站/虎牙/抖音），Text 帧忽略；
//! - [`connect_text`]：IRC 文本帧（Twitch），Binary 帧也照收。
//!
//! 斗鱼弹幕不走 WS：见 `crate::tcp`。

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use slive_core::error::SliveError;
use slive_core::ws::FrameSource;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async_tls, connect_async, MaybeTlsStream, WebSocketStream};

use crate::proxy_tunnel::connect_via_http_proxy;

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// 建立连接并追加业务头。
///
/// 必须由 URI 生成完整握手（含 `Sec-WebSocket-Key`）后再插头 —— 直接用 builder
/// 构造的 Request 会被 tungstenite 原样发出，因缺握手头而失败（桥层同修法）。
async fn connect(url: String, headers: Vec<(String, String)>) -> Result<WsStream, SliveError> {
    let mut request = url
        .into_client_request()
        .map_err(|e| SliveError::Websocket(format!("非法 WS 地址: {e}")))?;
    for (key, value) in headers {
        let name = key
            .parse::<tokio_tungstenite::tungstenite::http::HeaderName>()
            .map_err(|e| SliveError::Websocket(format!("非法头名: {e}")))?;
        let value = value
            .parse::<tokio_tungstenite::tungstenite::http::HeaderValue>()
            .map_err(|e| SliveError::Websocket(format!("非法头值: {e}")))?;
        request.headers_mut().insert(name, value);
    }

    let proxy_endpoint = request
        .uri()
        .host()
        .and_then(slive_core::proxy::resolve_http_proxy_endpoint_for_host);

    if let Some(endpoint) = proxy_endpoint {
        let target_host = request
            .uri()
            .host()
            .ok_or_else(|| SliveError::Websocket("WS 地址缺少主机名".to_string()))?
            .to_string();
        let default_port = match request.uri().scheme_str() {
            Some("wss") => 443,
            Some("ws") => 80,
            _ => 443,
        };
        let target_port = request.uri().port_u16().unwrap_or(default_port);
        let tcp = connect_via_http_proxy(&endpoint, &target_host, target_port)
            .await
            .map_err(|e| SliveError::Websocket(e.to_string()))?;
        let (stream, _response) = client_async_tls(request, tcp)
            .await
            .map_err(|e| SliveError::Websocket(e.to_string()))?;
        return Ok(stream);
    }

    let (stream, _response) = connect_async(request)
        .await
        .map_err(|e| SliveError::Websocket(e.to_string()))?;
    Ok(stream)
}

async fn connect_binary(url: String, headers: Vec<(String, String)>) -> Result<Box<dyn FrameSource>, SliveError> {
    Ok(Box::new(BinaryFrames {
        stream: connect(url, headers).await?,
    }))
}

/// 连接装配（URL/headers 来自核心契约）。
///
/// 桥层以 `pub use` 重导出此函数（`tests/manual_e2e.rs` 依赖该路径）。
pub async fn connect_ws_frame_source(
    url: String,
    headers: Vec<(String, String)>,
) -> Result<Box<dyn FrameSource>, SliveError> {
    connect_binary(url, headers).await
}

async fn connect_text(url: String, headers: Vec<(String, String)>) -> Result<Box<dyn FrameSource>, SliveError> {
    Ok(Box::new(TextFrames {
        stream: connect(url, headers).await?,
    }))
}

/// 二进制帧源（Text / Ping / Pong 忽略）。
pub struct BinaryFrames {
    stream: WsStream,
}

#[async_trait]
impl FrameSource for BinaryFrames {
    async fn next_frame(&mut self) -> Option<Result<Vec<u8>, SliveError>> {
        loop {
            match self.stream.next().await {
                None => return None,
                Some(Err(e)) => return Some(Err(SliveError::Websocket(e.to_string()))),
                Some(Ok(Message::Binary(data))) => return Some(Ok(data)),
                Some(Ok(Message::Close(_))) => return None,
                Some(Ok(_)) => continue,
            }
        }
    }

    async fn send(&mut self, frame: Vec<u8>) -> Result<(), SliveError> {
        self.stream
            .send(Message::Binary(frame))
            .await
            .map_err(|e| SliveError::Websocket(e.to_string()))
    }
}

/// 文本帧源（IRC over WS）：Binary 帧同样视为有效载荷。
pub struct TextFrames {
    stream: WsStream,
}

#[async_trait]
impl FrameSource for TextFrames {
    async fn next_frame(&mut self) -> Option<Result<Vec<u8>, SliveError>> {
        loop {
            match self.stream.next().await {
                None => return None,
                Some(Err(e)) => return Some(Err(SliveError::Websocket(e.to_string()))),
                Some(Ok(Message::Text(text))) => return Some(Ok(text.into_bytes())),
                Some(Ok(Message::Binary(data))) => return Some(Ok(data)),
                Some(Ok(Message::Close(_))) => return None,
                Some(Ok(_)) => continue,
            }
        }
    }

    async fn send(&mut self, frame: Vec<u8>) -> Result<(), SliveError> {
        let text = String::from_utf8(frame).map_err(|e| SliveError::Websocket(format!("IRC 帧非 UTF-8: {e}")))?;
        self.stream
            .send(Message::Text(text))
            .await
            .map_err(|e| SliveError::Websocket(e.to_string()))
    }
}

/// 二进制帧连接工厂（供各平台 `ConnectFactory` 使用）。
pub fn binary_factory(url: String, headers: Vec<(String, String)>) -> slive_core::ws::ConnectFactory {
    Box::new(move || {
        let url = url.clone();
        let headers = headers.clone();
        Box::pin(async move { connect_binary(url, headers).await })
    })
}

/// 文本帧连接工厂（Twitch 专用）。
pub fn text_factory(url: String, headers: Vec<(String, String)>) -> slive_core::ws::ConnectFactory {
    Box::new(move || {
        let url = url.clone();
        let headers = headers.clone();
        Box::pin(async move { connect_text(url, headers).await })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use slive_core::proxy::{set_proxy_config, ProxyConfig};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    #[tokio::test]
    async fn ws_connect_uses_http_connect_proxy_tunnel_with_basic_auth() {
        let _guard = crate::proxy_tunnel::TEST_MUTEX.lock().await;

        // 本地模拟 WS 服务端（模拟远端 irc-ws）
        let ws_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
        let ws_addr = ws_listener.local_addr().expect("ws addr");
        let ws_server = tokio::spawn(async move {
            let (tcp, _) = ws_listener.accept().await.expect("accept ws");
            let mut ws = accept_async(tcp).await.expect("ws handshake");
            let msg = ws.next().await.expect("has msg").expect("ok msg");
            assert_eq!(msg.into_text().unwrap(), "PING");
            ws.send(Message::Text("PONG".to_string()))
                .await
                .expect("send pong");
        });

        // 本地模拟 HTTP CONNECT 代理（校验 Basic 认证并透传到本地 WS 服务端）
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
        let proxy_addr = proxy_listener.local_addr().expect("proxy addr");
        let proxy_server = tokio::spawn(async move {
            let (mut client, _) = proxy_listener.accept().await.expect("accept client");
            let mut buf = Vec::new();
            let mut b = [0u8; 1];
            while !buf.ends_with(b"\r\n\r\n") {
                client.read_exact(&mut b).await.expect("read req");
                buf.push(b[0]);
            }
            let req = String::from_utf8_lossy(&buf).into_owned();
            assert!(
                req.starts_with("CONNECT example.invalid:8080 HTTP/1.1"),
                "必须保留原始域名与端口: {req}"
            );
            assert!(
                req.lines().any(|l| l
                    .eq_ignore_ascii_case("Proxy-Authorization: Basic dXNlcjpwYXNz")),
                "必须携带 Proxy-Authorization: {req}"
            );
            let mut upstream = TcpStream::connect(ws_addr).await.expect("connect ws");
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .expect("write 200");
            let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        });

        set_proxy_config(ProxyConfig {
            url: Some(format!("http://user:pass@127.0.0.1:{}", proxy_addr.port())),
            bypass_hosts: Vec::new(),
        })
        .expect("set proxy");

        let mut source = connect_text("ws://example.invalid:8080/".to_string(), Vec::new())
            .await
            .expect("WS over CONNECT 应成功");
        source.send(b"PING".to_vec()).await.expect("send ping");
        let reply = source.next_frame().await.expect("has frame").expect("ok");
        assert_eq!(reply, b"PONG");
        drop(source);

        ws_server.await.expect("ws join");
        proxy_server.await.expect("proxy join");
        let _ = set_proxy_config(ProxyConfig::default());
    }
}
