//! The two chii.in wiki jobs: the daily site statistics scraped from
//! /wiki/stats, and announcements of new topics in the wiki group to the QQ
//! group (through the OneBot outbox).

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use bgs_core::notify::format;
use bgs_proto::api::WikiStatsPoint;
use serde::Deserialize;

use crate::net::describe;
use crate::notify::{Notifier, ONEBOT};
use crate::now;
use crate::store::{NewMessage, Store};

/// The highest announced topic id (same key as Go).
const TOPIC_KEY: &str = "wiki_group_last_topic_id";

// --- Stats -------------------------------------------------------------------

/// Extracts the `CHART_SETS` object literal from the stats page and returns
/// it verbatim with its daily rows.
pub fn parse_stats(page: &str) -> Result<(String, Vec<WikiStatsPoint>)> {
    const MARKER: &str = "var CHART_SETS = ";
    let i = page.find(MARKER).ok_or_else(|| anyhow!("CHART_SETS not found"))?;
    let rest = &page[i + MARKER.len()..];
    let raw = &rest[..object_end(rest)?];
    #[derive(Deserialize)]
    struct Set {
        #[serde(default)]
        data: Vec<WikiStatsPoint>,
    }
    let mut sets: std::collections::HashMap<String, Set> = serde_json::from_str(raw).context("parse CHART_SETS")?;
    // Every set carries the same daily rows; take the first non-empty one.
    for key in ["register", "collection", "topics", "replies"] {
        if let Some(set) = sets.remove(key).filter(|s| !s.data.is_empty()) {
            return Ok((raw.to_string(), set.data));
        }
    }
    bail!("CHART_SETS contains no daily data")
}

/// The index just past the JSON object starting at the first `{`, honouring
/// strings and escapes.
fn object_end(s: &str) -> Result<usize> {
    let start = s.find('{').ok_or_else(|| anyhow!("CHART_SETS JSON object not found"))?;
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for (i, c) in s.bytes().enumerate().skip(start) {
        if escaped {
            escaped = false;
        } else if in_string {
            match c {
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
        } else {
            match c {
                b'"' => in_string = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(i + 1);
                    }
                }
                _ => {}
            }
        }
    }
    bail!("unterminated CHART_SETS JSON object")
}

/// Scrapes the stats page every `interval`. The page needs a signed-in
/// session, so this only runs with `BGM_COOKIE`.
pub async fn stats(store: Store, http: reqwest::Client, url: String, cookie: String, interval: Duration) {
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        match scrape(&store, &http, &url, &cookie).await {
            Ok((n, latest)) => tracing::info!(days = n, latest, "wiki stats scraped"),
            Err(err) => tracing::warn!(err = format!("{err:#}"), "wiki stats scrape"),
        }
    }
}

async fn scrape(store: &Store, http: &reqwest::Client, url: &str, cookie: &str) -> Result<(usize, String)> {
    let resp = http
        .get(url)
        .header(reqwest::header::COOKIE, cookie)
        .header(reqwest::header::ACCEPT, "text/html,application/xhtml+xml")
        .timeout(Duration::from_secs(45))
        .send()
        .await
        .map_err(|e| anyhow!("fetch: {}", describe(e)))?;
    if resp.status() != reqwest::StatusCode::OK {
        bail!("HTTP {}", resp.status().as_u16());
    }
    let body = read_limited(resp, 2 << 20).await?;
    let (raw, points) = parse_stats(&String::from_utf8_lossy(&body))?;
    store.upsert_wiki_stats(&points, &raw, now()).await
}

async fn read_limited(mut resp: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| anyhow!("read: {}", describe(e)))? {
        body.extend_from_slice(&chunk);
        if body.len() > limit {
            bail!("response larger than {limit} bytes");
        }
    }
    Ok(body)
}

// --- Topics ------------------------------------------------------------------

/// One entry of `next.bgm.tv/p1/groups/wiki/topics`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Topic {
    pub id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub creator: Creator,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Creator {
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub nickname: String,
}

#[derive(Deserialize)]
struct TopicPage {
    #[serde(default)]
    data: Vec<Topic>,
}

/// What a poll does given the stored watermark: `Err(max)` seeds it on the
/// first run (nothing is announced), `Ok(fresh)` lists topics newer than it,
/// oldest first. Bumped older topics stay below the watermark.
pub fn fresh_topics(last: Option<i64>, mut topics: Vec<Topic>) -> Result<Vec<Topic>, i64> {
    let max = topics.iter().map(|t| t.id).max().unwrap_or(0);
    let Some(last) = last else { return Err(max) };
    topics.retain(|t| t.id > last);
    topics.sort_by_key(|t| t.id);
    Ok(topics)
}

/// Polls the wiki group and queues one OneBot message per new topic. Each
/// message commits together with the advanced watermark, so a restart
/// neither repeats nor skips a topic.
pub async fn topics(store: Store, http: reqwest::Client, url: String, interval: Duration, notifier: Arc<Notifier>) {
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(err) = poll_topics(&store, &http, &url, &notifier).await {
            tracing::warn!(err = format!("{err:#}"), "wiki topics poll");
        }
    }
}

async fn poll_topics(store: &Store, http: &reqwest::Client, url: &str, notifier: &Notifier) -> Result<()> {
    let last = match store.get_config(TOPIC_KEY).await? {
        None => None,
        Some(raw) => match raw.trim().parse::<i64>() {
            Ok(id) if id > 0 => Some(id),
            _ => bail!("invalid stored watermark {raw:?}"),
        },
    };
    let resp = http
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| anyhow!("fetch: {}", describe(e)))?;
    if resp.status() != reqwest::StatusCode::OK {
        bail!("HTTP {}", resp.status().as_u16());
    }
    let page: TopicPage = serde_json::from_slice(&read_limited(resp, 1 << 20).await?).context("decode")?;
    match fresh_topics(last, page.data) {
        Err(0) => {}
        Err(max) => {
            store.set_config(TOPIC_KEY, &max.to_string()).await?;
            tracing::info!(last_id = max, "wiki topics watcher initialized");
        }
        Ok(fresh) => {
            for t in fresh {
                let text = format::wiki_topic(t.id, &t.title, &t.creator.nickname, &t.creator.username);
                let msg = NewMessage::text(ONEBOT, text).dedupe(format!("wiki_topic:{}", t.id));
                store.commit_notify(TOPIC_KEY, &t.id.to_string(), &[msg], now()).await?;
                notifier.wake(ONEBOT);
                tracing::info!(id = t.id, title = t.title, "wiki topic announced");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_page_parses_like_go() {
        let page = r#"<script>var CHART_SETS = {"register":{"label":"a \"}{\" b","data":[{"title":"3/1","date":"2026-03-01","register_total":5,"reply_8":2}]},"replies":{"data":[]}};var other = {"x":1};</script>"#;
        let (raw, points) = parse_stats(page).unwrap();
        assert_eq!(
            raw,
            &page["<script>var CHART_SETS = ".len()..page.len() - r#";var other = {"x":1};</script>"#.len()]
        );
        assert_eq!(points.len(), 1);
        assert_eq!((points[0].date.as_str(), points[0].register_total, points[0].reply_8), ("2026-03-01", 5, 2));
        for bad in ["nothing here", r#"var CHART_SETS = {"register":{"data":[]}}"#, r#"var CHART_SETS = {"a":"#] {
            assert!(parse_stats(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn topics_follow_the_watermark() {
        let t = |id: i64| Topic { id, ..Default::default() };
        assert_eq!(fresh_topics(None, vec![t(474082), t(463691)]).unwrap_err(), 474082, "first run seeds");
        let fresh = fresh_topics(Some(474082), vec![t(463691), t(474090), t(474085)]).unwrap();
        assert_eq!(fresh.iter().map(|t| t.id).collect::<Vec<_>>(), [474085, 474090], "bumped old topic ignored");
        assert!(fresh_topics(Some(474090), vec![]).unwrap().is_empty());
        let page: TopicPage = serde_json::from_str(
            r#"{"data":[{"id":474085,"title":"新帖一","createdAt":1,"creator":{"username":"bob","nickname":"鲍勃"}}]}"#,
        )
        .unwrap();
        let p = &page.data[0];
        assert_eq!(
            format::wiki_topic(p.id, &p.title, &p.creator.nickname, &p.creator.username),
            "维基小组新帖\n新帖一\n发帖人：鲍勃\nhttps://bgm.tv/group/topic/474085"
        );
    }
}
