//! Twitch IRC 行解析（对照 `twitch_danmaku.dart:73-103`，**逐条照搬 Dart 语义**）。
//!
//! IRC over WebSocket 的一个 WS 文本帧可含**多行**（`\r\n` 分隔），故先按行拆分再逐行解析。
//! 行格式：`@tags :source COMMAND #channel :trailing`
//!
//! ## 行为口径说明（2026-12 修订）
//!
//! | # | 项目 | 当前行为 |
//! |---|------|----------|
//! | Q-A | 缺 `display-name` / `color` | **已放宽**：缺 `display-name` 回退 `nick_of(source)`（两者皆空才丢弃）；缺 `color` 或非 `#RRGGBB` 十六进制回退白色 |
//! | Q-B | `PING` 对**整帧文本**做 `replaceFirst("PING","PONG")` | 维持既有口径，混帧时回包会带上后续 PRIVMSG 行 |
//! | Q-C | 行尾 `\r` | **已清理**：`parse_line` 入口去除 IRC CRLF 的行尾 `\r`，不污染消息正文 |
//!
//! 颜色值按 Dart 口径：去 `#` 后 `from_str_radix(16)`，再走
//! [`LiveMessageColor::number_to_color`]（与 B站 `numberToColor` 同一实现）。

use std::collections::HashMap;

use crate::models::{LiveMessage, LiveMessageColor, LiveMessageType};

/// 解析结果：一条 IRC 帧可能产生「若干消息 + 若干待发帧」（PING -> PONG）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IrcParseOutput {
    /// 解析出的业务消息。
    pub messages: Vec<LiveMessage>,
    /// 需要立即回发的帧（PONG；keepalive）。
    pub replies: Vec<String>,
}

/// 解析一个 WS 文本帧（可能含多行）。
///
/// Q-B：按 Dart 的顺序先做**整帧** PING 判定（`starts_with("PING")`），命中则回发
/// 「整帧把首个 PING 换成 PONG」；随后按 `\n` 逐行解析 `PRIVMSG`。
pub fn parse_frame(text: &str) -> IrcParseOutput {
    let mut out = IrcParseOutput::default();

    // Q-B（`twitch_danmaku.dart:77-80`）：Dart 先判「整帧是否以 PING 开头」，
    // 再 `replaceFirst`。混帧（首行 PING、后续 PRIVMSG）时回包会带上后续行 ——
    // 这是钉死的既有行为（Q8），**不得修**。
    if text.starts_with("PING") {
        out.replies.push(text.replacen("PING", "PONG", 1));
    }

    // Q-C：按 `\n` 拆行，行尾 `\r` 由 `parse_line` 去除，不污染消息正文。
    for line in text.split('\n') {
        let (tags, source, command, _channel, trailing) = parse_line(line);
        if command != "PRIVMSG" {
            continue;
        }
        if let Some(message) = build_chat_message(&tags, &source, &trailing) {
            out.messages.push(message);
        }
    }
    out
}

/// 拆分一行 IRC：`@tags :source COMMAND params... :trailing`。
///
/// 返回 `(tags, source, command, params, trailing)`；`params` 是 `#channel` 等中间参数。
pub fn parse_line(line: &str) -> (HashMap<String, String>, String, String, String, String) {
    // 去掉 IRC CRLF 行尾的 `\r`，避免污染消息正文（原 Q-C）。
    let mut rest = line.strip_suffix('\r').unwrap_or(line);

    let tags = match rest.strip_prefix('@') {
        Some(rest_tags) => match rest_tags.find(' ') {
            Some(pos) => {
                let parsed = parse_tags(&rest_tags[..pos]);
                rest = rest_tags[pos..].trim_start();
                parsed
            }
            None => {
                rest = "";
                HashMap::new()
            }
        },
        None => HashMap::new(),
    };

    let source = match rest.strip_prefix(':') {
        Some(rest_source) => match rest_source.find(' ') {
            Some(pos) => {
                let src = rest_source[..pos].to_string();
                rest = rest_source[pos..].trim_start();
                src
            }
            None => String::new(),
        },
        None => String::new(),
    };

    let command_end = rest.find(' ').unwrap_or(rest.len());
    let command = rest[..command_end].to_string();
    rest = rest[command_end..].trim_start();

    // 有 trailing（` :xxx`）时，中间参数与 trailing 分开；否则全部视为参数。
    let (params, trailing) = match rest.find(" :") {
        Some(pos) => (rest[..pos].trim().to_string(), rest[pos + 2..].to_string()),
        None => match rest.strip_prefix(':') {
            Some(t) => (String::new(), t.to_string()),
            None => (rest.trim().to_string(), String::new()),
        },
    };

    (tags, source, command, params, trailing)
}

/// 解析 `@k=v;k2=v2` 标签串（含 IRC 转义还原）。
pub fn parse_tags(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for part in raw.split(';') {
        if part.is_empty() {
            continue;
        }
        let (key, value) = match part.split_once('=') {
            Some((k, v)) => (k, unescape_tag(v)),
            None => (part, String::new()),
        };
        map.insert(key.to_string(), value);
    }
    map
}

/// IRC 标签转义还原（`\:` -> `;`、`\s` -> 空格、`\\` -> `\`、`\r`/`\n`）。
fn unescape_tag(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some(':') => out.push(';'),
            Some('s') => out.push(' '),
            Some('\\') => out.push('\\'),
            Some('r') => out.push('\r'),
            Some('n') => out.push('\n'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// `nick!user@host` -> `nick`（缺 `display-name` 标签时的回退用户名）。
pub fn nick_of(source: &str) -> String {
    source.split('!').next().unwrap_or(source).to_string()
}

/// 构造聊天消息。
///
/// `trailing` 为空时不产出。`display-name` 缺失或为空时回退到 `nick_of(source)`
/// （两者皆空才丢弃）；`color` 缺失或不是 6 位十六进制 `#RRGGBB` 时回退白色。
fn build_chat_message(
    tags: &HashMap<String, String>,
    source: &str,
    trailing: &str,
) -> Option<LiveMessage> {
    if trailing.is_empty() {
        return None;
    }
    let user_name = tags
        .get("display-name")
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let nick = nick_of(source);
            (!nick.is_empty()).then_some(nick)
        })?;
    let color = tags
        .get("color")
        .and_then(|raw| raw.strip_prefix('#'))
        .filter(|digits| digits.len() == 6 && digits.chars().all(|c| c.is_ascii_hexdigit()))
        .and_then(|digits| i32::from_str_radix(digits, 16).ok())
        .map(LiveMessageColor::number_to_color)
        .unwrap_or_else(LiveMessageColor::white);

    Some(LiveMessage {
        message_type: LiveMessageType::Chat,
        user_name,
        user_id: tags.get("user-id").filter(|s| !s.is_empty()).cloned(),
        message: trailing.to_string(),
        data: None,
        color,
        emoticons: None,
    })
}
