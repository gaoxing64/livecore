//! `log` → dispatcher 转发：宿主通过 `on_log` 回调接收 Rust 侧诊断。
//!
//! 级别策略与 `slive-host/src/logging.rs` 对齐：
//! 自有 crate（`slive_core` / `slive_host` / `slive_ffi`）放开到 Debug，
//! 第三方库（`reqwest` / `hyper` / `rustls` / `tungstenite` 等）仅转发 Warn 及以上。

use crate::dispatcher::{self, Event};

const OWN_CRATES: [&str; 3] = ["slive_core", "slive_host", "slive_ffi"];

struct FfiLogger;

impl log::Log for FfiLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        if OWN_CRATES.iter().any(|c| metadata.target().starts_with(c)) {
            metadata.level() <= log::Level::Debug
        } else {
            metadata.level() <= log::Level::Warn
        }
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        dispatcher::send(Event::Log {
            level: record.level() as i32,
            target: record.target().to_string(),
            message: record.args().to_string(),
        });
    }

    fn flush(&self) {}
}

static LOGGER: FfiLogger = FfiLogger;

/// 安装转发 logger（幂等；失败无副作用）。
pub fn install() {
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Debug);
}
