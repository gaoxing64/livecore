//! 首页推荐的热门目录扇出回退。
//!
//! Twitch 匿名客户端调用 `streams(after: $cursor)`（以及 `BrowsePage_Popular` 翻页）
//! 会从第 2 页起触发 `IntegrityCheckFailed`，且单页 `first` 被服务端限制在 `1..=30`。
//! 实测 `BrowsePage_AllDirectories`（无标签）+ 批量 `DirectoryPage_Game`（首页无 cursor）
//! 不受匿名翻页 Integrity 拦截，因此当原生 `streams` cursor 被拦截时，按波次从热门目录
//! 拉取更多在播房间并按观众数降序合并。

use std::cmp::Reverse;
use std::collections::{HashSet, VecDeque};

use serde_json::Value;

use crate::models::LiveRoomItem;

use super::gql::{self, RECOMMEND_DIRECTORY_FETCH_LIMIT, TOP_DIRECTORIES_LIMIT};
use super::gql_response::{self, GqlFailure};
use super::header::TWITCH_ACCEPT_LANGUAGE_ZH;
use super::rooms::stream_cards;
use super::site::TwitchSite;

/// 每波批量查询的热门目录数量（实测 12 目录 × 25 条 ≈ 1.5s / ~240 去重房间）。
pub(crate) const WAVE_DIRECTORY_COUNT: usize = 12;

/// 拉取全站热门目录 slug 列表（按观众数降序，去重）。
pub(crate) async fn fetch_top_directory_slugs(
    site: &TwitchSite,
) -> Result<VecDeque<String>, GqlFailure> {
    let body = gql::build_batch(&[gql::top_directories_operation(TOP_DIRECTORIES_LIMIT)]);
    let decoded = site
        .post_gql_with_language(&body, TWITCH_ACCEPT_LANGUAGE_ZH)
        .await
        .map_err(GqlFailure::Fatal)?;
    let data = gql_response::data(&decoded, "BrowsePage_AllDirectories")?;
    let connection = data.get("directoriesWithTags");
    let mut seen = HashSet::new();
    let mut slugs = VecDeque::new();
    for edge in gql_response::edges(connection) {
        let Some(slug) = edge
            .get("node")
            .and_then(|node| node.get("slug"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|slug| !slug.is_empty())
        else {
            continue;
        };
        if seen.insert(slug.to_string()) {
            slugs.push_back(slug.to_string());
        }
    }
    Ok(slugs)
}

/// 批量拉取一波热门目录下的在播房间，按观看人数降序稳定排序。
pub(crate) async fn fetch_directory_wave(
    site: &TwitchSite,
    slugs: &[String],
) -> Result<Vec<LiveRoomItem>, GqlFailure> {
    if slugs.is_empty() {
        return Ok(Vec::new());
    }
    let ops: Vec<Value> = slugs
        .iter()
        .map(|slug| gql::game_operation_with_limit(slug, None, RECOMMEND_DIRECTORY_FETCH_LIMIT))
        .collect();
    let body = gql::build_batch(&ops);
    let decoded = site
        .post_gql_with_language(&body, TWITCH_ACCEPT_LANGUAGE_ZH)
        .await
        .map_err(GqlFailure::Fatal)?;
    let envelopes = gql_response::batch_envelopes(&decoded, slugs.len(), "DirectoryPage_Game")?;
    let now = site.now_secs();
    let mut rooms = Vec::new();
    for envelope in envelopes {
        // 单个目录异常或缺失时跳过，不影响同波其他目录的展示。
        let Ok(data) = gql_response::data(envelope, "DirectoryPage_Game") else {
            continue;
        };
        let Some(connection) = data
            .get("game")
            .filter(|value| value.is_object())
            .and_then(|game| game.get("streams"))
        else {
            continue;
        };
        rooms.extend(stream_cards(now, connection));
    }
    rooms.sort_by_key(|room| Reverse(room.online));
    Ok(rooms)
}
