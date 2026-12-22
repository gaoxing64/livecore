//! 抖音官方网页扫码登录协议核心（纯协议逻辑，零 WebView / 零网络依赖）。
//!
//! 架构职责（对齐 AC-39 / J-6 / AC-40）：
//! - 集中维护抖音扫码登录的官方入口、域名优先级、拦截路径、风控关键词与参数；
//! - 生成供 WebView（InAppWebView / WebKitGTK）注入的 `documentStart` 拦截脚本；
//! - 解析拦截到的 `get_qrcode` / `check_qrconnect` 响应、DOM 二维码与验证码信号；
//! - 按域名优先级去重合并 Cookie（含 `HttpOnly`），过滤空值与 `'deleted'`，绝不打印或
//!   在错误消息中拼接 Cookie / Token / 二维码明文。

use std::collections::{BTreeMap, BTreeSet};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::SliveError;

/// 默认官方登录入口（免点击直接展示二维码并下发 `.douyin.com` 会话 Cookie）。
pub const DEFAULT_ENTRY_URL: &str = "https://creator.douyin.com/";
/// 备用官方登录入口列表。
pub const FALLBACK_ENTRY_URLS: &[&str] = &[
    "https://www.douyin.com/login_page?service=https%3A%2F%2Flive.douyin.com",
    "https://www.douyin.com/user/self",
];
/// Linux `webkit_webview` 在确认登录后用于补齐目标域 Cookie 的校准地址。
pub const COOKIE_VERIFY_URL: &str = "https://live.douyin.com/";
/// Cookie 读取域名（按优先级从高到低排列）。
pub const COOKIE_DOMAINS: &[&str] = &[
    ".douyin.com",
    "live.douyin.com",
    "www.douyin.com",
    "login.douyin.com",
];
/// 对应 `COOKIE_DOMAINS` 的 Cookie 查询 URL。
pub const COOKIE_URLS: &[&str] = &[
    "https://live.douyin.com/",
    "https://www.douyin.com/",
    "https://douyin.com/",
    "https://login.douyin.com/",
];
/// 判定登录成功的核心 `HttpOnly` Cookie（满足任一即可进入账号核验）。
pub const LOGIN_COOKIE_KEYS: &[&str] = &["sessionid", "sessionid_ss"];
/// 建议优先保留顺序的关联 Cookie 键。
pub const EXTRA_COOKIE_KEYS: &[&str] = &["sid_tt", "sid_guard", "uid_tt", "ttwid"];
/// 获取二维码接口路径。
pub const GET_QRCODE_PATH: &str = "/passport/web/get_qrcode/";
/// 轮询扫码状态接口路径。
pub const CHECK_QRCONNECT_PATH: &str = "/passport/web/check_qrconnect/";
/// 推荐 Cookie 轮询间隔（毫秒）。
pub const POLL_INTERVAL_MS: u32 = 1500;
/// 命中风控限流（`error_code=7`）时的默认退避秒数。
pub const RATE_LIMIT_BACKOFF_SECS: u32 = 10;
/// 页面验证码 / 二次安全验证文本特征。
pub const VERIFICATION_KEYWORDS: &[&str] = &[
    "验证码中间页",
    "安全验证",
    "拖动滑块",
    "请完成验证",
];
/// 验证码 iframe URL 关键词。
pub const VERIFICATION_IFRAME_PATTERNS: &[&str] = &["verify", "captcha", "secsdk"];
/// JS -> Native 的 InAppWebView handler 名称。
pub const BRIDGE_HANDLER_NAME: &str = "douyinQrEvent";

/// 扫码登录配置（由 Rust 下发给前端 WebView 宿主，确保单一真源）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DouyinQrConfig {
    pub entry_url: String,
    pub fallback_entry_urls: Vec<String>,
    pub cookie_verify_url: String,
    pub cookie_domains: Vec<String>,
    pub cookie_urls: Vec<String>,
    pub login_cookie_keys: Vec<String>,
    pub extra_cookie_keys: Vec<String>,
    pub get_qrcode_path: String,
    pub check_qrconnect_path: String,
    pub poll_interval_ms: u32,
    pub rate_limit_backoff_secs: u32,
    pub verification_keywords: Vec<String>,
    pub verification_iframe_patterns: Vec<String>,
    pub bridge_handler_name: String,
}

/// 扫码登录协议事件类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DouyinQrEventKind {
    /// 获取到新的二维码（来自 `get_qrcode`、`check_qrconnect` 的 `status=4` 或 DOM 兜底）。
    QrCode,
    /// 等待扫码（`status=1` / `"new"`）。
    Waiting,
    /// 已扫码，待手机端确认（`status=2` / `"scanned"`）。
    Scanned,
    /// 已确认登录（`status=3` / `"confirmed"`）。
    Confirmed,
    /// 二维码已过期（`status=5` / `"expired"`）。
    Expired,
    /// 命中限流（`error_code=7`），调用方须退避且**不得**轮换当前二维码。
    RateLimited,
    /// 需要交互式验证（`error_code=2046` 或检测到滑块/验证码中间页）。
    NeedsVerification,
    /// 协议或参数错误（如 `error_code=4031`）。
    Error,
}

/// 解析后的抖音扫码事件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DouyinQrEvent {
    pub kind: DouyinQrEventKind,
    /// 去除 `data:image/...;base64,` 前缀后的纯 base64 PNG 数据。
    pub qrcode_base64: Option<String>,
    /// 二维码内容链接（无图片字节时可用本地二维码库渲染）。
    pub qrcode_index_url: Option<String>,
    /// 过期时间戳（Unix 秒）。
    pub expire_at: Option<i64>,
    /// 已校验为 `https://*.douyin.com` 的登录回跳地址。
    pub redirect_url: Option<String>,
    /// 服务端错误码（如有）。
    pub error_code: Option<i64>,
    /// 限流建议退避秒数（如有）。
    pub retry_after_secs: Option<u32>,
    /// 安全的用户可读提示（绝不含 Cookie / Token / 原始响应体）。
    pub message: String,
}

/// 从 WebView Cookie 存储读取的单条 Cookie。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DouyinCookieInput {
    pub name: String,
    pub value: String,
    pub domain: String,
}

/// Cookie 去重与校验结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DouyinCookieResult {
    /// 是否包含至少一个有效的核心登录 Cookie（`sessionid` 或 `sessionid_ss`）。
    pub has_login_cookie: bool,
    /// 标准化 `k=v; k2=v2` 请求头串（非登录态可能仅含 `ttwid` 等辅助键）。
    pub cookie_header: String,
    /// 供 `setSiteAttrs` / `getAccountInfo` 消费的 `{"cookie":"..."}`；未登录时为空串。
    pub credential_json: String,
    /// 命中的 Cookie 键名列表（脱敏诊断用，不含任何明文值）。
    pub present_keys: Vec<String>,
}

#[derive(Deserialize)]
struct BridgeEnvelope {
    #[serde(rename = "type")]
    event_type: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    body: String,
    #[serde(rename = "dataUrl", default)]
    data_url: String,
    #[serde(default)]
    reason: String,
}

/// 返回默认的抖音扫码登录配置。
pub fn qr_login_config() -> DouyinQrConfig {
    DouyinQrConfig {
        entry_url: DEFAULT_ENTRY_URL.to_string(),
        fallback_entry_urls: FALLBACK_ENTRY_URLS.iter().map(|s| (*s).to_string()).collect(),
        cookie_verify_url: COOKIE_VERIFY_URL.to_string(),
        cookie_domains: COOKIE_DOMAINS.iter().map(|s| (*s).to_string()).collect(),
        cookie_urls: COOKIE_URLS.iter().map(|s| (*s).to_string()).collect(),
        login_cookie_keys: LOGIN_COOKIE_KEYS.iter().map(|s| (*s).to_string()).collect(),
        extra_cookie_keys: EXTRA_COOKIE_KEYS.iter().map(|s| (*s).to_string()).collect(),
        get_qrcode_path: GET_QRCODE_PATH.to_string(),
        check_qrconnect_path: CHECK_QRCONNECT_PATH.to_string(),
        poll_interval_ms: POLL_INTERVAL_MS,
        rate_limit_backoff_secs: RATE_LIMIT_BACKOFF_SECS,
        verification_keywords: VERIFICATION_KEYWORDS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        verification_iframe_patterns: VERIFICATION_IFRAME_PATTERNS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        bridge_handler_name: BRIDGE_HANDLER_NAME.to_string(),
    }
}

/// 生成跨 WebView（InAppWebView + WebKitGTK）统一的 `documentStart` 拦截脚本。
pub fn build_intercept_script() -> String {
    let cfg = qr_login_config();
    let handler = serde_json::to_string(&cfg.bridge_handler_name).unwrap_or_else(|_| "\"douyinQrEvent\"".to_string());
    let get_qr_path = serde_json::to_string(&cfg.get_qrcode_path).unwrap_or_else(|_| "\"/passport/web/get_qrcode/\"".to_string());
    let check_path = serde_json::to_string(&cfg.check_qrconnect_path).unwrap_or_else(|_| "\"/passport/web/check_qrconnect/\"".to_string());
    let keywords = serde_json::to_string(&cfg.verification_keywords).unwrap_or_else(|_| "[]".to_string());
    let iframe_patterns = serde_json::to_string(&cfg.verification_iframe_patterns).unwrap_or_else(|_| "[]".to_string());

    format!(
        r#"(function () {{
  if (window.__goliveDouyinQrInstalled) return;
  window.__goliveDouyinQrInstalled = true;

  var HANDLER = {handler};
  var GET_QR_PATH = {get_qr_path};
  var CHECK_PATH = {check_path};
  var VERIFY_KEYWORDS = {keywords};
  var VERIFY_IFRAMES = {iframe_patterns};
  var lastDomQr = "";
  var lastVerifyAt = 0;

  function emit(payload) {{
    try {{
      var raw = JSON.stringify(payload);
      if (window.flutter_inappwebview && typeof window.flutter_inappwebview.callHandler === "function") {{
        window.flutter_inappwebview.callHandler(HANDLER, raw);
      }} else if (
        window.webkit &&
        window.webkit.messageHandlers &&
        window.webkit.messageHandlers.msgToNative &&
        typeof window.webkit.messageHandlers.msgToNative.postMessage === "function"
      ) {{
        window.webkit.messageHandlers.msgToNative.postMessage(raw);
      }}
    }} catch (_) {{}}
  }}

  function isTargetUrl(rawUrl) {{
    if (!rawUrl) return false;
    try {{
      var parsed = new URL(String(rawUrl), window.location.href);
      var host = (parsed.hostname || "").toLowerCase();
      if (host !== "douyin.com" && !host.endsWith(".douyin.com")) return false;
      return parsed.pathname.indexOf(GET_QR_PATH) !== -1 || parsed.pathname.indexOf(CHECK_PATH) !== -1;
    }} catch (_) {{
      return false;
    }}
  }}

  function reportApi(url, body) {{
    if (!isTargetUrl(url) || typeof body !== "string" || !body) return;
    emit({{ type: "api", url: String(url), body: body }});
  }}

  if (typeof window.fetch === "function") {{
    var origFetch = window.fetch;
    window.fetch = function () {{
      var args = arguments;
      var reqUrl = "";
      try {{
        var first = args[0];
        reqUrl = typeof first === "string" ? first : (first && first.url ? String(first.url) : "");
      }} catch (_) {{}}
      var promise = origFetch.apply(this, args);
      if (isTargetUrl(reqUrl) && promise && typeof promise.then === "function") {{
        promise.then(function (resp) {{
          try {{
            if (resp && typeof resp.clone === "function") {{
              resp.clone().text().then(function (text) {{
                reportApi(reqUrl, text);
              }}).catch(function () {{}});
            }}
          }} catch (_) {{}}
        }}).catch(function () {{}});
      }}
      return promise;
    }};
  }}

  if (typeof window.XMLHttpRequest === "function") {{
    var origOpen = XMLHttpRequest.prototype.open;
    var origSend = XMLHttpRequest.prototype.send;
    XMLHttpRequest.prototype.open = function (method, url) {{
      this.__goliveTargetUrl = url ? String(url) : "";
      return origOpen.apply(this, arguments);
    }};
    XMLHttpRequest.prototype.send = function () {{
      var xhr = this;
      var url = xhr.__goliveTargetUrl || "";
      if (isTargetUrl(url) && !xhr.__goliveHooked) {{
        xhr.__goliveHooked = true;
        xhr.addEventListener("load", function () {{
          try {{
            if (xhr.responseType === "" || xhr.responseType === "text") {{
              reportApi(url, xhr.responseText);
            }}
          }} catch (_) {{}}
        }});
      }}
      return origSend.apply(this, arguments);
    }};
  }}

  function detectVerification() {{
    try {{
      var now = Date.now();
      if (now - lastVerifyAt < 3000) return;
      var iframes = document.querySelectorAll("iframe[src]");
      for (var i = 0; i < iframes.length; i++) {{
        var src = (iframes[i].getAttribute("src") || "").toLowerCase();
        for (var j = 0; j < VERIFY_IFRAMES.length; j++) {{
          if (src.indexOf(VERIFY_IFRAMES[j]) !== -1) {{
            lastVerifyAt = now;
            emit({{ type: "verification", reason: "captcha_iframe" }});
            return;
          }}
        }}
      }}
      var text = document.body ? (document.body.innerText || "") : "";
      if (text) {{
        for (var k = 0; k < VERIFY_KEYWORDS.length; k++) {{
          if (text.indexOf(VERIFY_KEYWORDS[k]) !== -1) {{
            lastVerifyAt = now;
            emit({{ type: "verification", reason: "captcha_text" }});
            return;
          }}
        }}
      }}
    }} catch (_) {{}}
  }}

  function emitDomQr(dataUrl) {{
    if (!dataUrl || typeof dataUrl !== "string") return;
    if (dataUrl.indexOf("data:image/") !== 0 || dataUrl.length < 200) return;
    if (dataUrl === lastDomQr) return;
    lastDomQr = dataUrl;
    emit({{ type: "dom_qr", dataUrl: dataUrl }});
  }}

  function scanDomQr() {{
    if (window.top !== window) return;
    try {{
      var imgs = document.querySelectorAll('img[alt*="二维码"], [class*="qrcode"] img');
      for (var i = 0; i < imgs.length; i++) {{
        var img = imgs[i];
        var src = img.getAttribute("src") || img.src || "";
        if (src.indexOf("data:image/") === 0) {{
          emitDomQr(src);
          return;
        }}
      }}
      var canvases = document.querySelectorAll("canvas");
      for (var j = 0; j < canvases.length; j++) {{
        var c = canvases[j];
        var rect = c.getBoundingClientRect();
        var w = rect.width || c.width;
        var h = rect.height || c.height;
        if (w < 120 || w > 520 || h < 120 || h > 520) continue;
        var ratio = w / h;
        if (ratio < 0.82 || ratio > 1.18) continue;
        try {{
          var dataUrl = c.toDataURL("image/png");
          if (dataUrl && dataUrl.length > 200) {{
            emitDomQr(dataUrl);
            return;
          }}
        }} catch (_) {{}}
      }}
    }} catch (_) {{}}
  }}

  var scanTimer = null;
  function scheduleScan() {{
    if (scanTimer) return;
    scanTimer = setTimeout(function () {{
      scanTimer = null;
      detectVerification();
      scanDomQr();
    }}, 400);
  }}

  function startObserver() {{
    if (!document.documentElement) {{
      setTimeout(startObserver, 100);
      return;
    }}
    scheduleScan();
    try {{
      var obs = new MutationObserver(scheduleScan);
      obs.observe(document.documentElement, {{ childList: true, subtree: true, attributes: true, attributeFilter: ["src", "alt", "class"] }});
    }} catch (_) {{}}
    var checks = 0;
    var iv = setInterval(function () {{
      checks += 1;
      scheduleScan();
      if (checks >= 12) clearInterval(iv);
    }}, 1000);
  }}

  if (document.readyState === "loading") {{
    document.addEventListener("DOMContentLoaded", startObserver, {{ once: true }});
  }} else {{
    startObserver();
  }}
}})();"#
    )
}

/// 解析来自 WebView JS 桥接层的原始 JSON 消息（使用系统当前时间）。
pub fn parse_qr_event(raw_json: &str) -> Result<DouyinQrEvent, SliveError> {
    parse_qr_event_at(raw_json, current_epoch_secs())
}

/// 可注入当前时间戳的解析入口，供单元测试确定性验证过期时间换算。
pub fn parse_qr_event_at(raw_json: &str, now_secs: i64) -> Result<DouyinQrEvent, SliveError> {
    let envelope: BridgeEnvelope = serde_json::from_str(raw_json)
        .map_err(|_| SliveError::decode("扫码事件消息格式非法"))?;

    match envelope.event_type.as_str() {
        "api" => parse_api_event(&envelope.url, &envelope.body, now_secs),
        "dom_qr" => {
            let base64 = strip_data_uri_prefix(&envelope.data_url)
                .ok_or_else(|| SliveError::decode("DOM 二维码数据无效"))?;
            Ok(DouyinQrEvent {
                kind: DouyinQrEventKind::QrCode,
                qrcode_base64: Some(base64),
                qrcode_index_url: None,
                expire_at: None,
                redirect_url: None,
                error_code: None,
                retry_after_secs: None,
                message: "请使用抖音 APP 扫描二维码登录".to_string(),
            })
        }
        "verification" => Ok(DouyinQrEvent {
            kind: DouyinQrEventKind::NeedsVerification,
            qrcode_base64: None,
            qrcode_index_url: None,
            expire_at: None,
            redirect_url: None,
            error_code: None,
            retry_after_secs: None,
            message: match envelope.reason.as_str() {
                "captcha_iframe" | "captcha_text" => "检测到安全验证，请在官方登录页完成验证".to_string(),
                _ => "需要完成官方安全验证".to_string(),
            },
        }),
        _ => Err(SliveError::invalid_input("未知的扫码事件类型")),
    }
}

fn parse_api_event(url: &str, body: &str, now_secs: i64) -> Result<DouyinQrEvent, SliveError> {
    if !is_douyin_https_url(url) {
        return Err(SliveError::invalid_input("非抖音官方域名事件已忽略"));
    }
    let path = url_path(url);
    if path.contains(GET_QRCODE_PATH) {
        parse_get_qrcode_body(body, now_secs)
    } else if path.contains(CHECK_QRCONNECT_PATH) {
        parse_check_qrconnect_body(body, now_secs)
    } else {
        Err(SliveError::invalid_input("不支持的抖音登录接口路径"))
    }
}

fn parse_get_qrcode_body(body: &str, now_secs: i64) -> Result<DouyinQrEvent, SliveError> {
    let value: Value =
        serde_json::from_str(body).map_err(|_| SliveError::decode("get_qrcode 响应非合法 JSON"))?;
    let data = value.get("data").and_then(Value::as_object);
    let error_code = extract_error_code(&value, data);

    if let Some(code) = error_code {
        if code != 0 {
            return Ok(map_error_code_event(code));
        }
    }

    let Some(data) = data else {
        return Ok(simple_event(
            DouyinQrEventKind::Error,
            None,
            "获取二维码失败：响应缺少数据字段",
        ));
    };

    let qrcode_base64 = data
        .get("qrcode")
        .and_then(Value::as_str)
        .and_then(strip_data_uri_prefix);
    let qrcode_index_url = data
        .get("qrcode_index_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let expire_at = extract_expire_at(data.get("expire_time"), now_secs);

    if qrcode_base64.is_none() && qrcode_index_url.is_none() {
        return Ok(simple_event(
            DouyinQrEventKind::Error,
            error_code,
            "获取二维码失败：未返回二维码图片或链接",
        ));
    }

    Ok(DouyinQrEvent {
        kind: DouyinQrEventKind::QrCode,
        qrcode_base64,
        qrcode_index_url,
        expire_at,
        redirect_url: None,
        error_code: None,
        retry_after_secs: None,
        message: "请使用抖音 APP 扫描二维码登录".to_string(),
    })
}

fn parse_check_qrconnect_body(body: &str, now_secs: i64) -> Result<DouyinQrEvent, SliveError> {
    let value: Value = serde_json::from_str(body)
        .map_err(|_| SliveError::decode("check_qrconnect 响应非合法 JSON"))?;
    let data = value.get("data").and_then(Value::as_object);
    let error_code = extract_error_code(&value, data);

    // 优先处理明确风控/验证/参数错误码（error_code=7 必须退避且不轮换二维码）。
    if let Some(code) = error_code {
        if code != 0 {
            return Ok(map_error_code_event(code));
        }
    }

    let Some(data) = data else {
        return Ok(simple_event(
            DouyinQrEventKind::Waiting,
            None,
            "等待扫码",
        ));
    };

    let status_token = data.get("status").map(|v| match v {
        Value::String(s) => s.trim().to_ascii_lowercase(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    });

    match status_token.as_deref() {
        Some("1") | Some("new") => Ok(simple_event(
            DouyinQrEventKind::Waiting,
            None,
            "请使用抖音 APP 扫描二维码登录",
        )),
        Some("2") | Some("scanned") => Ok(simple_event(
            DouyinQrEventKind::Scanned,
            None,
            "已扫描，请在抖音 APP 上确认登录",
        )),
        Some("3") | Some("confirmed") => {
            let redirect_url = data
                .get("redirect_url")
                .and_then(Value::as_str)
                .filter(|u| is_douyin_https_url(u))
                .map(str::to_string);
            Ok(DouyinQrEvent {
                kind: DouyinQrEventKind::Confirmed,
                qrcode_base64: None,
                qrcode_index_url: None,
                expire_at: None,
                redirect_url,
                error_code: None,
                retry_after_secs: None,
                message: "已确认登录，正在同步会话凭证…".to_string(),
            })
        }
        Some("4") => {
            let qrcode_base64 = data
                .get("qrcode")
                .and_then(Value::as_str)
                .and_then(strip_data_uri_prefix);
            let qrcode_index_url = data
                .get("qrcode_index_url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let expire_at = extract_expire_at(data.get("expire_time"), now_secs);
            if qrcode_base64.is_some() || qrcode_index_url.is_some() {
                Ok(DouyinQrEvent {
                    kind: DouyinQrEventKind::QrCode,
                    qrcode_base64,
                    qrcode_index_url,
                    expire_at,
                    redirect_url: None,
                    error_code: None,
                    retry_after_secs: None,
                    message: "二维码已自动刷新，请重新扫描".to_string(),
                })
            } else {
                Ok(simple_event(
                    DouyinQrEventKind::Waiting,
                    None,
                    "正在更新二维码…",
                ))
            }
        }
        Some("5") | Some("expired") => Ok(simple_event(
            DouyinQrEventKind::Expired,
            None,
            "二维码已过期，请点击刷新",
        )),
        _ => {
            let top_msg = value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if top_msg.eq_ignore_ascii_case("error") {
                Ok(simple_event(
                    DouyinQrEventKind::Error,
                    error_code,
                    "扫码状态异常，请刷新或打开官方登录页",
                ))
            } else {
                Ok(simple_event(
                    DouyinQrEventKind::Waiting,
                    None,
                    "等待扫码",
                ))
            }
        }
    }
}

fn map_error_code_event(code: i64) -> DouyinQrEvent {
    match code {
        2046 => DouyinQrEvent {
            kind: DouyinQrEventKind::NeedsVerification,
            qrcode_base64: None,
            qrcode_index_url: None,
            expire_at: None,
            redirect_url: None,
            error_code: Some(code),
            retry_after_secs: None,
            message: "需要完成二次安全验证，请打开官方登录页继续".to_string(),
        },
        7 => DouyinQrEvent {
            kind: DouyinQrEventKind::RateLimited,
            qrcode_base64: None,
            qrcode_index_url: None,
            expire_at: None,
            redirect_url: None,
            error_code: Some(code),
            retry_after_secs: Some(RATE_LIMIT_BACKOFF_SECS),
            message: format!("操作过于频繁，已暂停刷新 {} 秒（请保留当前二维码）", RATE_LIMIT_BACKOFF_SECS),
        },
        4031 => DouyinQrEvent {
            kind: DouyinQrEventKind::Error,
            qrcode_base64: None,
            qrcode_index_url: None,
            expire_at: None,
            redirect_url: None,
            error_code: Some(code),
            retry_after_secs: None,
            message: "官方登录接口校验未通过，请打开官方登录页完成登录".to_string(),
        },
        _ => DouyinQrEvent {
            kind: DouyinQrEventKind::Error,
            qrcode_base64: None,
            qrcode_index_url: None,
            expire_at: None,
            redirect_url: None,
            error_code: Some(code),
            retry_after_secs: None,
            message: format!("抖音登录返回错误码 {code}，请重试或打开官方登录页"),
        },
    }
}

fn simple_event(kind: DouyinQrEventKind, error_code: Option<i64>, message: &str) -> DouyinQrEvent {
    DouyinQrEvent {
        kind,
        qrcode_base64: None,
        qrcode_index_url: None,
        expire_at: None,
        redirect_url: None,
        error_code,
        retry_after_secs: None,
        message: message.to_string(),
    }
}

fn extract_error_code(root: &Value, data: Option<&serde_json::Map<String, Value>>) -> Option<i64> {
    if let Some(code) = data.and_then(|d| d.get("error_code")).and_then(parse_i64_lenient) {
        if code != 0 {
            return Some(code);
        }
    }
    root.get("error_code").and_then(parse_i64_lenient)
}

fn parse_i64_lenient(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn extract_expire_at(raw: Option<&Value>, now_secs: i64) -> Option<i64> {
    let val = raw.and_then(parse_i64_lenient)?;
    if val <= 0 {
        return None;
    }
    // 毫秒时间戳 -> 秒；大于 1e9 视为 Unix 秒；其余视为相对有效期秒数。
    if val >= 1_000_000_000_000 {
        Some(val / 1000)
    } else if val >= 1_000_000_000 {
        Some(val)
    } else {
        Some(now_secs + val)
    }
}

fn strip_data_uri_prefix(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.len() > 11 && trimmed[..11].eq_ignore_ascii_case("data:image/") {
        let (_, rest) = trimmed.split_once(";base64,")?;
        rest.trim()
    } else {
        trimmed
    };
    let cleaned: String = candidate.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("null") || cleaned.eq_ignore_ascii_case("undefined") {
        None
    } else {
        Some(cleaned)
    }
}

/// 按域名优先级去重合并抖音 Cookie，过滤空值、`'deleted'` 与非法字符。
pub fn merge_cookies(cookies: &[DouyinCookieInput]) -> DouyinCookieResult {
    let mut best: BTreeMap<String, (usize, String)> = BTreeMap::new();

    for entry in cookies {
        let name = entry.name.trim();
        let value = entry.value.trim();
        let domain = entry.domain.trim().to_ascii_lowercase();

        if name.is_empty()
            || value.is_empty()
            || value.eq_ignore_ascii_case("deleted")
            || name.contains(';')
            || name.contains('\r')
            || name.contains('\n')
            || value.contains('\r')
            || value.contains('\n')
        {
            continue;
        }
        let Some(priority) = domain_priority(&domain) else {
            continue;
        };

        let replace = match best.get(name) {
            None => true,
            Some((existing_prio, _)) => priority <= *existing_prio,
        };
        if replace {
            best.insert(name.to_string(), (priority, value.to_string()));
        }
    }

    let mut ordered_pairs: Vec<String> = Vec::with_capacity(best.len());
    let mut seen: BTreeSet<String> = BTreeSet::new();

    for key in LOGIN_COOKIE_KEYS.iter().chain(EXTRA_COOKIE_KEYS.iter()) {
        if let Some((_, val)) = best.get(*key) {
            ordered_pairs.push(format!("{key}={val}"));
            seen.insert((*key).to_string());
        }
    }
    for (name, (_, val)) in &best {
        if seen.insert(name.clone()) {
            ordered_pairs.push(format!("{name}={val}"));
        }
    }

    let has_login_cookie = LOGIN_COOKIE_KEYS.iter().any(|k| best.contains_key(*k));
    let cookie_header = ordered_pairs.join("; ");
    let credential_json = if has_login_cookie {
        serde_json::json!({ "cookie": cookie_header }).to_string()
    } else {
        String::new()
    };
    let present_keys = best.keys().cloned().collect();

    DouyinCookieResult {
        has_login_cookie,
        cookie_header,
        credential_json,
        present_keys,
    }
}

fn domain_priority(domain: &str) -> Option<usize> {
    let bare = domain.strip_prefix('.').unwrap_or(domain);
    if bare != "douyin.com" && !bare.ends_with(".douyin.com") {
        return None;
    }
    if domain == ".douyin.com" || domain == "douyin.com" {
        return Some(0);
    }
    for (idx, candidate) in COOKIE_DOMAINS.iter().enumerate() {
        if domain == *candidate {
            return Some(idx);
        }
    }
    Some(COOKIE_DOMAINS.len())
}

fn is_douyin_https_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority
        .split('@')
        .next_back()
        .unwrap_or_default()
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    host == "douyin.com" || host.ends_with(".douyin.com")
}

fn url_path(raw: &str) -> &str {
    let without_scheme = raw
        .trim()
        .strip_prefix("https://")
        .or_else(|| raw.trim().strip_prefix("http://"))
        .unwrap_or(raw.trim());
    let Some(slash_idx) = without_scheme.find('/') else {
        return "/";
    };
    let path_and_query = &without_scheme[slash_idx..];
    path_and_query.split(['?', '#']).next().unwrap_or(path_and_query)
}

fn current_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_exposes_expected_endpoints_and_domain_priority() {
        let cfg = qr_login_config();
        assert_eq!(cfg.entry_url, "https://creator.douyin.com/");
        assert!(!cfg.fallback_entry_urls.is_empty());
        assert_eq!(cfg.cookie_domains[0], ".douyin.com");
        assert!(cfg.login_cookie_keys.contains(&"sessionid".to_string()));
        assert!(cfg.login_cookie_keys.contains(&"sessionid_ss".to_string()));
        assert_eq!(cfg.poll_interval_ms, 1500);
        assert_eq!(cfg.rate_limit_backoff_secs, 10);
    }

    #[test]
    fn intercept_script_targets_both_engines_and_endpoints() {
        let script = build_intercept_script();
        assert!(script.contains("window.__goliveDouyinQrInstalled"));
        assert!(script.contains("flutter_inappwebview"));
        assert!(script.contains("msgToNative"));
        assert!(script.contains(GET_QRCODE_PATH));
        assert!(script.contains(CHECK_QRCONNECT_PATH));
        assert!(script.contains("XMLHttpRequest"));
        assert!(script.contains("resp.clone().text()"));
        assert!(script.contains("captcha"));
    }

    #[test]
    fn parses_get_qrcode_strips_data_uri_and_normalizes_expiry() {
        let envelope = json!({
            "type": "api",
            "url": "https://login.douyin.com/passport/web/get_qrcode/?aid=6383",
            "body": json!({
                "message": "success",
                "data": {
                    "qrcode": "data:image/png;base64,iVBORw0KGgo=",
                    "qrcode_index_url": "https://sso.douyin.com/qr?token=abc",
                    "expire_time": 180
                }
            }).to_string()
        })
        .to_string();

        let evt = parse_qr_event_at(&envelope, 1_700_000_000).expect("应成功解析");
        assert_eq!(evt.kind, DouyinQrEventKind::QrCode);
        assert_eq!(evt.qrcode_base64.as_deref(), Some("iVBORw0KGgo="));
        assert_eq!(
            evt.qrcode_index_url.as_deref(),
            Some("https://sso.douyin.com/qr?token=abc")
        );
        assert_eq!(evt.expire_at, Some(1_700_000_180));
    }

    #[test]
    fn parses_check_qrconnect_statuses_numeric_and_string() {
        for (status, expected) in [
            (json!(1), DouyinQrEventKind::Waiting),
            (json!("new"), DouyinQrEventKind::Waiting),
            (json!(2), DouyinQrEventKind::Scanned),
            (json!("scanned"), DouyinQrEventKind::Scanned),
            (json!(3), DouyinQrEventKind::Confirmed),
            (json!("confirmed"), DouyinQrEventKind::Confirmed),
            (json!(5), DouyinQrEventKind::Expired),
            (json!("expired"), DouyinQrEventKind::Expired),
        ] {
            let envelope = json!({
                "type": "api",
                "url": "https://login.douyin.com/passport/web/check_qrconnect/",
                "body": json!({
                    "message": "success",
                    "data": {
                        "status": status,
                        "redirect_url": "https://live.douyin.com/"
                    }
                }).to_string()
            })
            .to_string();

            let evt = parse_qr_event_at(&envelope, 1_700_000_000).expect("应成功解析");
            assert_eq!(evt.kind, expected, "status={status}");
            if expected == DouyinQrEventKind::Confirmed {
                assert_eq!(evt.redirect_url.as_deref(), Some("https://live.douyin.com/"));
            }
        }
    }

    #[test]
    fn parses_inline_refresh_status_4_as_new_qrcode() {
        let envelope = json!({
            "type": "api",
            "url": "https://login.douyin.com/passport/web/check_qrconnect/",
            "body": json!({
                "message": "success",
                "data": {
                    "status": 4,
                    "qrcode": "AAAA",
                    "expire_time": 1_700_000_200
                }
            }).to_string()
        })
        .to_string();

        let evt = parse_qr_event_at(&envelope, 1_700_000_000).expect("应成功解析");
        assert_eq!(evt.kind, DouyinQrEventKind::QrCode);
        assert_eq!(evt.qrcode_base64.as_deref(), Some("AAAA"));
        assert_eq!(evt.expire_at, Some(1_700_000_200));
    }

    #[test]
    fn handles_error_codes_2046_7_and_4031() {
        for (code, expected_kind) in [
            (2046, DouyinQrEventKind::NeedsVerification),
            (7, DouyinQrEventKind::RateLimited),
            (4031, DouyinQrEventKind::Error),
        ] {
            let envelope = json!({
                "type": "api",
                "url": "https://login.douyin.com/passport/web/check_qrconnect/",
                "body": json!({
                    "message": "error",
                    "data": {
                        "error_code": code,
                        "description": "secret_token_should_not_leak"
                    }
                }).to_string()
            })
            .to_string();

            let evt = parse_qr_event_at(&envelope, 1_700_000_000).expect("应成功解析");
            assert_eq!(evt.kind, expected_kind);
            assert_eq!(evt.error_code, Some(code));
            assert!(!evt.message.contains("secret_token_should_not_leak"));
            if code == 7 {
                assert_eq!(evt.retry_after_secs, Some(RATE_LIMIT_BACKOFF_SECS));
            }
        }
    }

    #[test]
    fn rejects_non_douyin_redirect_and_non_douyin_api_url() {
        let bad_api = json!({
            "type": "api",
            "url": "https://evil.example/passport/web/get_qrcode/",
            "body": "{}"
        })
        .to_string();
        assert!(parse_qr_event_at(&bad_api, 1_700_000_000).is_err());

        let bad_redirect = json!({
            "type": "api",
            "url": "https://login.douyin.com/passport/web/check_qrconnect/",
            "body": json!({
                "message": "success",
                "data": {
                    "status": 3,
                    "redirect_url": "https://evil.example/steal"
                }
            }).to_string()
        })
        .to_string();
        let evt = parse_qr_event_at(&bad_redirect, 1_700_000_000).expect("确认状态仍应成功");
        assert_eq!(evt.kind, DouyinQrEventKind::Confirmed);
        assert!(evt.redirect_url.is_none());
    }

    #[test]
    fn merge_cookies_applies_domain_priority_filters_deleted_and_other_domains() {
        let result = merge_cookies(&[
            DouyinCookieInput {
                name: "sessionid".into(),
                value: "from_login".into(),
                domain: "login.douyin.com".into(),
            },
            DouyinCookieInput {
                name: "sessionid".into(),
                value: "from_root".into(),
                domain: ".douyin.com".into(),
            },
            DouyinCookieInput {
                name: "sessionid_ss".into(),
                value: "deleted".into(),
                domain: ".douyin.com".into(),
            },
            DouyinCookieInput {
                name: "ttwid".into(),
                value: "ttw".into(),
                domain: "live.douyin.com".into(),
            },
            DouyinCookieInput {
                name: "other".into(),
                value: "ignore".into(),
                domain: "evil.com".into(),
            },
            DouyinCookieInput {
                name: "bad\r\nkey".into(),
                value: "x".into(),
                domain: ".douyin.com".into(),
            },
        ]);

        assert!(result.has_login_cookie);
        assert_eq!(result.cookie_header, "sessionid=from_root; ttwid=ttw");
        assert_eq!(
            result.credential_json,
            r#"{"cookie":"sessionid=from_root; ttwid=ttw"}"#
        );
        assert_eq!(result.present_keys, vec!["sessionid", "ttwid"]);
    }

    #[test]
    fn merge_cookies_without_sessionid_returns_empty_credential_json() {
        let result = merge_cookies(&[DouyinCookieInput {
            name: "ttwid".into(),
            value: "guest".into(),
            domain: ".douyin.com".into(),
        }]);
        assert!(!result.has_login_cookie);
        assert_eq!(result.credential_json, "");
        assert_eq!(result.present_keys, vec!["ttwid"]);
    }

    #[test]
    fn decode_error_never_leaks_cookie_or_payload() {
        let raw = json!({
            "type": "api",
            "url": "https://login.douyin.com/passport/web/check_qrconnect/",
            "body": "sessionid=TOPSECRET_NOT_JSON"
        })
        .to_string();
        let err = parse_qr_event_at(&raw, 1_700_000_000).expect_err("应报解码错误");
        assert!(!err.to_string().contains("TOPSECRET"));
    }
}
