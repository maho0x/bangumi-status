//! Message texts. The channel tags (`#炸了`, `#降级`, `#活了`, `#日报`) and
//! wording are byte-for-byte the Go notifier's: `scripts/telegram-incidents.py`
//! rebuilds incident history by parsing the Telegram channel.

use bgs_proto::api::Overall;
use bgs_proto::{Kind, Status};

use crate::cst;

/// Where a message is posted, which decides markup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Style {
    /// Telegram HTML: bold domains, messages can be edited.
    Telegram,
    /// QQ plain text (official bot and OneBot): no edits, and domains use a
    /// full-width dot.
    Qq,
}

impl Style {
    fn domain(self, d: &str) -> String {
        match self {
            Style::Telegram => format!("<b>{}</b>", html_escape(d)),
            Style::Qq => qq_domain(d),
        }
    }
}

/// Escapes like Go's `html.EscapeString`.
pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '\'' => out.push_str("&#39;"),
            '"' => out.push_str("&#34;"),
            c => out.push(c),
        }
    }
    out
}

/// Swaps "." for a full-width "．": the QQ platform refuses messages with URLs
/// outside the bot's ICP-registered whitelist, and a bare "bgm.tv" reads as one.
pub fn qq_domain(d: &str) -> String {
    d.replace('.', "．")
}

/// `t` as Beijing wall-clock time, with the date only when it falls on a
/// different CST day than `reference`.
pub fn moment(t: i64, reference: i64) -> String {
    let (d, h, m, s) = cst::civil(t);
    if d == cst::date(reference) {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{:02}-{:02} {h:02}:{m:02}:{s:02}", d.month(), d.day())
    }
}

/// `1 小时 2 分 3 秒`, omitting zero parts; at least one second.
pub fn approx_duration(secs: i64) -> String {
    let total = secs.max(1);
    let (h, m, s) = (total / 3600, total % 3600 / 60, total % 60);
    let mut parts = Vec::new();
    if h > 0 {
        parts.push(format!("{h} 小时"));
    }
    if m > 0 {
        parts.push(format!("{m} 分"));
    }
    if s > 0 || parts.is_empty() {
        parts.push(format!("{s} 秒"));
    }
    parts.join(" ")
}

/// One line of an outage message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutageLine<'a> {
    pub domain: &'a str,
    pub status: Status,
}

pub fn outage(style: Style, opened_at: i64, lines: &[OutageLine<'_>]) -> String {
    let down = lines.iter().any(|l| l.status == Status::Down);
    let mut b = String::from(if down { "Bangumi 可能Boom了\n" } else { "Bangumi 有点不对劲\n" });
    b.push_str(&format!("在 {}\n", moment(opened_at, opened_at)));
    for l in lines {
        let d = style.domain(l.domain);
        if l.status == Status::Down {
            b.push_str(&format!("🔴 {d} 中断\n"));
        } else {
            b.push_str(&format!("🟡 {d} 响应异常\n"));
        }
    }
    b.push_str(if down { "#炸了" } else { "#降级" });
    b
}

pub fn recovery(style: Style, started: i64, recovered: i64, domains: &[String], max_dur: i64) -> String {
    let joined = domains
        .iter()
        .map(|d| if style == Style::Qq { qq_domain(d) } else { html_escape(d) })
        .collect::<Vec<_>>()
        .join("、");
    let (open, close) = if style == Style::Telegram { ("<b>", "</b>") } else { ("", "") };
    format!(
        "Bangumi 活了！\n开始于 {}\n恢复于 {}\n{open}{joined}{close} 恢复正常，这次大概炸了 {open}{}{close}。\n#活了",
        moment(started, recovered),
        moment(recovered, started),
        approx_duration(max_dur),
    )
}

/// One main site's line in the daily report.
#[derive(Clone, Debug, PartialEq)]
pub struct DailyItem {
    pub domain: String,
    pub status: Status,
    pub uptime: f64,
}

pub fn daily_report(date: &str, items: &[DailyItem]) -> String {
    let mut b = String::new();
    if items.iter().all(|i| i.status == Status::Ok) {
        b.push_str(&format!("🎉 班固米昨天没炸！ ({date}) 🎉\n"));
        b.push_str("太棒了！班固米 (bangumi.tv, bgm.tv) 在昨天服务一切正常，いちご100%！\n");
    } else {
        b.push_str(&format!("💥 班固米昨天炸了！ ({date}) 💥\n"));
        for i in items {
            match i.status {
                Status::Degraded => b.push_str(&format!("• {}：降级（{:.2}%）\n", i.domain, i.uptime)),
                Status::Down => b.push_str(&format!("• {}：中断（{:.2}%）\n", i.domain, i.uptime)),
                _ => {}
            }
        }
    }
    b.push_str("#日报");
    b
}

/// The pinned summary tracks authenticated access.
const SUMMARY_ROWS: [(&str, &str); 4] = [
    ("bgm.tv", "bgm.tv"),
    ("bangumi.tv", "bangumi.tv"),
    ("next.bgm.tv", "next.bgm.tv/p1"),
    ("api.bgm.tv", "api.bgm.tv"),
];

/// The pinned channel summary, stamped with `now` (UTC).
pub fn summary(overall: &Overall, now: i64) -> String {
    let rows: Vec<(Status, f64)> = SUMMARY_ROWS
        .iter()
        .map(|(_, domain)| {
            overall
                .components
                .iter()
                .rfind(|c| c.domain == *domain && c.kind != Kind::Guest)
                .map_or((Status::None, 0.0), |c| (c.status, c.uptime))
        })
        .collect();
    let affected = rows.iter().filter(|(s, _)| s.is_incident()).count();
    let worst = rows.iter().fold(Status::Ok, |w, (s, _)| w.worst(*s));
    let mut b = String::from("📊 <b>Bangumi Status</b>\n");
    b.push_str(&match worst {
        Status::Degraded => format!("🟡 <b>部分服务异常（{affected} 个）</b>\n"),
        Status::Down => format!("🔴 <b>服务中断（{affected} 个）</b>\n"),
        Status::None => "⚪ <b>部分服务缺少近期探针数据</b>\n".into(),
        Status::Ok => "✅ <b>全部系统正常</b>\n".into(),
    });
    // Monospace table; the longest name, "next.bgm.tv", pads to 13.
    b.push_str("\n<code>");
    for ((label, _), (status, uptime)) in SUMMARY_ROWS.iter().zip(&rows) {
        let tag = match status {
            Status::Ok => " OK ",
            Status::Degraded => "WARN",
            Status::Down => "DOWN",
            Status::None => " —  ",
        };
        b.push_str(&format!("{label:<13} [{tag}] {}\n", uptime_short(*uptime)));
    }
    b.push_str("</code>");
    let online = overall.probes.iter().filter(|p| p.online).count();
    let (d, h, m, _) = cst::civil_at(now, 0);
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    b.push_str(&format!(
        "\n📡 {online}/{} 探针  ·  🕐 {} {:02} {h:02}:{m:02} UTC",
        overall.probes.len(),
        MONTHS[(d.month() - 1) as usize],
        d.day()
    ));
    b
}

fn uptime_short(u: f64) -> String {
    if u <= 0.0 {
        "  —   ".into()
    } else if u >= 99.995 {
        "100%  ".into()
    } else {
        format!("{u:5.2}%")
    }
}

/// A snapshot this old is not presented as current.
const MENTION_STALE_AFTER: i64 = 120;
/// A component's newest observation must be this fresh to be shown.
const MENTION_FRESH_FOR: i64 = 180;

/// The reply when someone mentions the bot in the QQ group: every
/// authenticated component, as the page shows it.
pub fn mention_status(overall: Option<&Overall>, now: i64, page_url: &str) -> String {
    let unavailable = format!("Bangumi 状态暂时无法获取，请稍后再试。\n{page_url}");
    let Some(o) = overall.filter(|o| !o.components.is_empty() && now - o.updated_at <= MENTION_STALE_AFTER) else {
        return unavailable;
    };
    let rows: Vec<String> = o
        .components
        .iter()
        .filter(|c| c.kind == Kind::Auth)
        .map(|c| {
            let fresh = c.last_check > 0 && (now - c.last_check).abs() <= MENTION_FRESH_FOR;
            let name = match if fresh { c.status } else { Status::None } {
                Status::None => "⚪ 无近期有效数据",
                Status::Ok => "🟢 正常",
                Status::Degraded => "🟡 异常",
                Status::Down => "🔴 中断",
            };
            format!("{}（登录）：{name}", c.domain)
        })
        .collect();
    if rows.is_empty() {
        return format!("Bangumi 登录状态暂时无法获取，请稍后再试。\n{page_url}");
    }
    let (d, h, m, s) = cst::civil(o.updated_at);
    format!(
        "Bangumi 站点状态（北京时间 {:02}/{:02} {h:02}:{m:02}:{s:02}）\n{}\n{page_url}",
        d.month(),
        d.day(),
        rows.join("\n")
    )
}

/// A new topic in the Bangumi wiki group.
pub fn wiki_topic(id: i64, title: &str, nickname: &str, username: &str) -> String {
    let author = [nickname.trim(), username.trim()].into_iter().find(|s| !s.is_empty()).unwrap_or("未知用户");
    let title = match title.trim() {
        "" => format!("话题 #{id}"),
        t => t.to_string(),
    };
    format!("维基小组新帖\n{title}\n发帖人：{author}\nhttps://bgm.tv/group/topic/{id}")
}

/// Probe credential notices for operators and the admin chat. `components`
/// are labels.
pub fn credential_invalid(probe: &str, components: &[String]) -> String {
    format!(
        "探针凭证失效：{probe}\n这些检测的凭证连续被拒绝，而其他探针正常：{}\n该探针在这些检测上暂停投票，更换凭证或恢复成功后自动恢复。",
        components.join("、")
    )
}

pub fn credential_restored(probe: &str, components: &[String]) -> String {
    format!("探针凭证恢复：{probe}\n{} 的凭证检测已恢复正常，重新参与投票。", components.join("、"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bgs_proto::api::{ComponentStatus, Probe};

    const T: i64 = 1_796_486_400 + 3600 * 10 + 15 * 60; // 2026-12-06 10:15:00 CST

    #[test]
    fn moments_and_durations() {
        assert_eq!(moment(T, T), "10:15:00");
        assert_eq!(moment(T, T + 86_400), "12-06 10:15:00");
        assert_eq!(approx_duration(0), "1 秒");
        assert_eq!(approx_duration(3600), "1 小时");
        assert_eq!(approx_duration(3723), "1 小时 2 分 3 秒");
        assert_eq!(approx_duration(120), "2 分");
        assert_eq!(html_escape(r#"<a href="x">'&'</a>"#), "&lt;a href=&#34;x&#34;&gt;&#39;&amp;&#39;&lt;/a&gt;");
    }

    #[test]
    fn daily_reports_match_go() {
        let ok = |d: &str, u| DailyItem { domain: d.into(), status: Status::Ok, uptime: u };
        assert_eq!(
            daily_report("2026-03-01", &[ok("bgm.tv", 100.0), ok("bangumi.tv", 99.9)]),
            "🎉 班固米昨天没炸！ (2026-03-01) 🎉\n太棒了！班固米 (bangumi.tv, bgm.tv) 在昨天服务一切正常，いちご100%！\n#日报"
        );
        let items = [
            DailyItem { domain: "bgm.tv".into(), status: Status::Down, uptime: 91.2345 },
            DailyItem { domain: "bangumi.tv".into(), status: Status::Degraded, uptime: 99.5 },
        ];
        assert_eq!(
            daily_report("2026-03-02", &items),
            "💥 班固米昨天炸了！ (2026-03-02) 💥\n• bgm.tv：中断（91.23%）\n• bangumi.tv：降级（99.50%）\n#日报"
        );
    }

    fn comp(domain: &str, kind: Kind, status: Status, uptime: f64) -> ComponentStatus {
        ComponentStatus {
            domain: domain.into(),
            kind,
            label: String::new(),
            status,
            uptime,
            since: None,
            outage_status: None,
            days: vec![],
            last_check: T - 30,
            probe_views: vec![],
            incidents: vec![],
            median_latency_ms: None,
        }
    }

    fn overall() -> Overall {
        let probe = |name: &str, online| Probe {
            name: name.into(),
            region: "jp".into(),
            last_seen: 0,
            online,
            protocol: None,
            version: None,
            standing: None,
        };
        Overall {
            status: Status::Down,
            message: String::new(),
            updated_at: T,
            components: vec![
                comp("bgm.tv", Kind::Auth, Status::Down, 97.1234),
                comp("bgm.tv", Kind::Guest, Status::Ok, 99.5),
                comp("bangumi.tv", Kind::Auth, Status::Ok, 99.999),
                comp("next.bgm.tv/p1", Kind::Auth, Status::Degraded, 88.0),
                comp("api.bgm.tv", Kind::Auth, Status::Degraded, 0.0),
            ],
            probes: vec![probe("a", true), probe("b", false), probe("c", true)],
            online: vec![],
        }
    }

    #[test]
    fn summary_matches_go() {
        // Go golden, with "DATE T" filled in.
        let want = "📊 <b>Bangumi Status</b>\n🔴 <b>服务中断（3 个）</b>\n\n<code>bgm.tv        [DOWN] 97.12%\nbangumi.tv    [ OK ] 100%  \nnext.bgm.tv   [WARN] 88.00%\napi.bgm.tv    [WARN]   —   \n</code>\n📡 2/3 探针  ·  🕐 Dec 06 02:15 UTC";
        assert_eq!(summary(&overall(), T), want);
        let empty = Overall {
            status: Status::None,
            message: String::new(),
            updated_at: 0,
            components: vec![],
            probes: vec![],
            online: vec![],
        };
        let want = "📊 <b>Bangumi Status</b>\n⚪ <b>部分服务缺少近期探针数据</b>\n\n<code>bgm.tv        [ —  ]   —   \nbangumi.tv    [ —  ]   —   \nnext.bgm.tv   [ —  ]   —   \napi.bgm.tv    [ —  ]   —   \n</code>\n📡 0/0 探针  ·  🕐 Dec 06 02:15 UTC";
        assert_eq!(summary(&empty, T), want);
    }

    #[test]
    fn mention_replies_match_the_node_script() {
        let url = "https://bgm-status.ry.mk";
        let mut o = overall();
        o.components[2].last_check = T - 600; // stale bangumi.tv
        assert_eq!(
            mention_status(Some(&o), T + 5, url),
            "Bangumi 站点状态（北京时间 12/06 10:15:00）\nbgm.tv（登录）：🔴 中断\nbangumi.tv（登录）：⚪ 无近期有效数据\nnext.bgm.tv/p1（登录）：🟡 异常\napi.bgm.tv（登录）：🟡 异常\nhttps://bgm-status.ry.mk"
        );
        assert_eq!(
            mention_status(Some(&o), T + 600, url),
            "Bangumi 状态暂时无法获取，请稍后再试。\nhttps://bgm-status.ry.mk"
        );
        assert_eq!(mention_status(None, T, url), "Bangumi 状态暂时无法获取，请稍后再试。\nhttps://bgm-status.ry.mk");
    }

    #[test]
    fn wiki_topics_match_go() {
        assert_eq!(
            wiki_topic(42, " 标题 ", "", "user"),
            "维基小组新帖\n标题\n发帖人：user\nhttps://bgm.tv/group/topic/42"
        );
        assert_eq!(wiki_topic(7, "", " ", ""), "维基小组新帖\n话题 #7\n发帖人：未知用户\nhttps://bgm.tv/group/topic/7");
    }
}
