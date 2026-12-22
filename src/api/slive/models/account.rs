//! 账号模型镜像。

pub use slive_core::models::{AccountInfo, QrCode, QrPollResult, QrStatus};
pub use slive_core::platforms::douyin::qr_login::{
    DouyinCookieInput, DouyinCookieResult, DouyinQrConfig, DouyinQrEvent, DouyinQrEventKind,
};

#[flutter_rust_bridge::frb(mirror(QrStatus))]
pub enum _QrStatus {
    Loading,
    Unscanned,
    Scanned,
    Expired,
    Failed,
}

#[flutter_rust_bridge::frb(mirror(QrCode))]
pub struct _QrCode {
    pub key: String,
    pub url: String,
    pub created_at: Option<i64>,
    pub expire_at: Option<i64>,
}

#[flutter_rust_bridge::frb(mirror(QrPollResult))]
pub struct _QrPollResult {
    pub status: QrStatus,
    pub credential: String,
    pub message: String,
}

#[flutter_rust_bridge::frb(mirror(AccountInfo))]
pub struct _AccountInfo {
    pub name: Option<String>,
    pub avatar: Option<String>,
    pub uid: Option<String>,
    pub credential: String,
    pub is_valid: bool,
}

#[flutter_rust_bridge::frb(mirror(DouyinQrConfig))]
pub struct _DouyinQrConfig {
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

#[flutter_rust_bridge::frb(mirror(DouyinQrEventKind))]
pub enum _DouyinQrEventKind {
    QrCode,
    Waiting,
    Scanned,
    Confirmed,
    Expired,
    RateLimited,
    NeedsVerification,
    Error,
}

#[flutter_rust_bridge::frb(mirror(DouyinQrEvent))]
pub struct _DouyinQrEvent {
    pub kind: DouyinQrEventKind,
    pub qrcode_base64: Option<String>,
    pub qrcode_index_url: Option<String>,
    pub expire_at: Option<i64>,
    pub redirect_url: Option<String>,
    pub error_code: Option<i64>,
    pub retry_after_secs: Option<u32>,
    pub message: String,
}

#[flutter_rust_bridge::frb(mirror(DouyinCookieInput))]
pub struct _DouyinCookieInput {
    pub name: String,
    pub value: String,
    pub domain: String,
}

#[flutter_rust_bridge::frb(mirror(DouyinCookieResult))]
pub struct _DouyinCookieResult {
    pub has_login_cookie: bool,
    pub cookie_header: String,
    pub credential_json: String,
    pub present_keys: Vec<String>,
}
