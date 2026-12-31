//! 运行期 HTTP 代理设置门面（FRB）。

use flutter_rust_bridge::frb;
use slive_core::proxy::{set_proxy_config, ProxyConfig};

use super::error::CoreError;

/// 设置全局运行期 HTTP/HTTPS 代理配置。
///
/// 传 `proxy_url: None` 或空白字符串表示切换为直连（并停止回退 `SLIVE_PROXY_URL`）。
/// 调用成功后立即递增代理代数，后续 HTTP / WebSocket / TCP 请求热生效。
#[frb(sync)]
pub fn set_http_proxy(
    proxy_url: Option<String>,
    bypass_hosts: Vec<String>,
) -> Result<(), CoreError> {
    set_proxy_config(ProxyConfig {
        url: proxy_url,
        bypass_hosts,
    })
    .map_err(CoreError::from)
}
