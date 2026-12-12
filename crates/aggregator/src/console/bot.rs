//! The Telegram bot's private-chat commands for operators. It long-polls
//! `getUpdates`, so only one aggregator per bot token may run it (it is off
//! under `NOTIFY_DRY_RUN`, which a shadow instance uses).
//!
//! Replies go straight to the Bot API rather than through the outbox: some
//! carry probe tokens, which must never be stored.

use std::sync::Arc;
use std::time::Duration;

use bgs_core::notify::format::{html_escape, moment};
use bgs_proto::console::{ConsoleProbe, IssuedToken};
use serde_json::{Value, json};

use super::probes;
use crate::auth::hash_token;
use crate::http::App;
use crate::notify::telegram::{Bot, CallError};
use crate::now;
use crate::store::OperatorRow;

pub async fn run(app: Arc<App>, bot: Bot) {
    loop {
        match bot.call("getMe", &json!({})).await {
            Ok(me) => {
                if let Some(u) = me["username"].as_str() {
                    let _ = app.console.bot_username.set(u.to_string());
                    tracing::info!(bot = u, "telegram bot commands enabled");
                }
                break;
            }
            Err(err) => {
                tracing::warn!(%err, "telegram getMe failed");
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        }
    }
    let commands = json!({
        "scope": { "type": "all_private_chats" },
        "commands": [
            { "command": "probes", "description": "我的探针" },
            { "command": "new", "description": "新建探针：/new <名称> <地区>" },
            { "command": "rotate", "description": "重新签发令牌：/rotate <名称>" },
            { "command": "remove", "description": "停用探针：/remove <名称>" },
            { "command": "mute", "description": "暂停通知" },
            { "command": "unmute", "description": "恢复通知" },
            { "command": "help", "description": "帮助" },
        ],
    });
    if let Err(err) = bot.call("setMyCommands", &commands).await {
        tracing::warn!(%err, "telegram setMyCommands failed");
    }

    let mut offset = 0i64;
    loop {
        let body = json!({ "offset": offset, "timeout": 50, "allowed_updates": ["message"] });
        match bot.call_within("getUpdates", &body, Duration::from_secs(65)).await {
            Ok(Value::Array(updates)) => {
                for u in updates {
                    offset = offset.max(u["update_id"].as_i64().unwrap_or(0) + 1);
                    let m = &u["message"];
                    let (Some(chat), Some(text)) = (m["chat"]["id"].as_i64(), m["text"].as_str()) else { continue };
                    if m["chat"]["type"] != "private" {
                        continue;
                    }
                    let reply = respond(&app, &chat.to_string(), text).await;
                    let msg = json!({
                        "chat_id": chat,
                        "text": reply,
                        "parse_mode": "HTML",
                        "link_preview_options": { "is_disabled": true },
                    });
                    if let Err(err) = bot.call("sendMessage", &msg).await {
                        tracing::warn!(%err, "telegram bot reply failed");
                    }
                }
            }
            Ok(_) => {}
            Err(CallError::Api { code: 409, description, .. }) => {
                tracing::warn!(
                    description,
                    "telegram getUpdates conflict: another consumer or a webhook holds this bot"
                );
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            Err(err) => {
                tracing::warn!(%err, "telegram getUpdates failed");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

/// `/cmd@bot arg…` → `("cmd", [arg…])`.
pub fn parse(text: &str) -> Option<(String, Vec<&str>)> {
    let mut words = text.split_whitespace();
    let cmd = words.next()?.strip_prefix('/')?;
    let cmd = cmd.split('@').next().unwrap_or_default().to_ascii_lowercase();
    Some((cmd, words.collect()))
}

fn help(app: &App) -> String {
    format!(
        "<b>Bangumi Status 探针机器人</b>\n\
         在 {}/console 用 Bangumi 账号登录，点「绑定 Telegram」，再把 <code>/start 绑定码</code> 发给我。\n\n\
         绑定后可用：\n\
         /probes — 我的探针\n\
         /new 地区 — 新建探针，例如 <code>/new jp</code>（名称自动取 jp-1；也可以 <code>/new tokyo jp</code>）\n\
         /rotate 名称 — 重新签发令牌（旧令牌立即失效）；也用来给旧探针换上专属令牌\n\
         /remove 名称 — 停用探针\n\
         /mute、/unmute — 暂停、恢复通知\n\
         /unlink — 解除绑定",
        html_escape(&app.cfg.public_url)
    )
}

/// The reply (HTML) to one private message.
pub async fn respond(app: &App, chat: &str, text: &str) -> String {
    let Some((cmd, args)) = parse(text) else { return help(app) };
    match cmd.as_str() {
        "start" if args.len() == 1 => return link(app, chat, args[0]).await,
        "start" | "help" => return help(app),
        _ => {}
    }
    let op = match app.store.operator_by_chat(chat).await {
        Ok(Some(op)) if op.status == "active" => op,
        Ok(Some(_)) => return "这个运营者账号已被停用。".into(),
        Ok(None) => return format!("这个聊天还没有绑定运营者。\n\n{}", help(app)),
        Err(err) => {
            tracing::error!(err = format!("{err:#}"), "bot operator lookup");
            return "内部错误，请稍后再试。".into();
        }
    };
    match command(app, &op, chat, &cmd, &args).await {
        Ok(reply) => reply,
        Err(e) => {
            if let probes::Error::Internal(err) = &e {
                tracing::error!(err = format!("{err:#}"), cmd, "bot command");
            }
            html_escape(&e.to_string())
        }
    }
}

async fn link(app: &App, chat: &str, code: &str) -> String {
    let r = async {
        let Some(id) = app.store.take_link_code(&hash_token(&code.to_ascii_uppercase()), now()).await? else {
            return anyhow::Ok("绑定码无效或已过期，请在控制台重新获取。".to_string());
        };
        app.store.link_telegram(id, chat).await?;
        let slug = app.store.operator(id).await?.map(|o| o.slug).unwrap_or_default();
        tracing::info!(operator = slug, "telegram chat linked");
        Ok(format!(
            "已绑定运营者 <b>{}</b>。探针离线、凭证失效、版本过旧和试用期结束时，我会在这里通知你。发送 /probes 查看探针。",
            html_escape(&slug)
        ))
    };
    r.await.unwrap_or_else(|err| {
        tracing::error!(err = format!("{err:#}"), "bot link");
        "内部错误，请稍后再试。".into()
    })
}

async fn command(app: &App, op: &OperatorRow, chat: &str, cmd: &str, args: &[&str]) -> Result<String, probes::Error> {
    let usage = |u: &str| Err(probes::Error::Invalid(format!("用法：{u}")));
    Ok(match (cmd, args) {
        ("probes", _) => list(app, op).await?,
        ("new", [region]) => issued("已创建探针", &probes::create(app, op, "", region).await?),
        ("new", [suffix, region]) => issued("已创建探针", &probes::create(app, op, suffix, region).await?),
        ("new", _) => return usage("/new 地区 或 /new 名称 地区，例如 /new jp、/new tokyo jp"),
        ("rotate", [name]) => {
            let before = probes::to_console(app, probes::owned(app, op, name).await?, now());
            let t = probes::rotate(app, op, name).await?;
            let shared = op.share_oauth
                && app.console.sealer.is_some()
                && app.store.oauth(op.id).await?.is_some_and(|t| t.expires_at > now());
            rotated(&before, &t, shared)
        }
        ("rotate", _) => return usage("/rotate 名称"),
        ("remove", [name]) => {
            let name = probes::retire(app, op, name).await?;
            format!(
                "已停用探针 <code>{}</code>，它的令牌已吊销，历史数据保留。用 /rotate 可以重新启用。",
                html_escape(&name)
            )
        }
        ("remove", _) => return usage("/remove 名称"),
        ("mute" | "unmute", _) => {
            let muted = cmd == "mute";
            app.store.update_operator_settings(op.id, Some(muted), None).await?;
            if muted { "已暂停通知。发送 /unmute 恢复。" } else { "已恢复通知。" }.into()
        }
        ("unlink", _) => {
            app.store.unlink_telegram(chat).await?;
            "已解除绑定，不会再收到通知。".into()
        }
        _ => help(app),
    })
}

/// Placeholders the operator replaces with their own credentials. Cookies
/// never pass through the bot: they go straight into the server's shell.
const COOKIE_HOLE: &str = "<Cookie>";
const UA_HOLE: &str = "<浏览器 UA>";

fn issued(what: &str, t: &IssuedToken) -> String {
    // Signed-in checks come first: the alerting components are the main
    // sites' signed-in pages, and only a probe with a cookie checks them.
    let creds = format!("BGM_COOKIE='{COOKIE_HOLE}' BGM_USER_AGENT='{UA_HOLE}'");
    let install = match t.install.strip_suffix(" bash") {
        Some(head) => format!("{head} {creds} bash"),
        None => t.install.clone(),
    };
    let docker = match t.docker.rsplit_once(' ') {
        Some((head, image)) => {
            format!("{head} -e 'BGM_COOKIE={COOKIE_HOLE}' -e 'BGM_USER_AGENT={UA_HOLE}' {image}")
        }
        None => t.docker.clone(),
    };
    format!(
        "{what} <code>{}</code>。令牌只显示这一次，请妥善保存（也可以删掉这条消息）。\n\n\
         在服务器上运行（Linux，已是 root 可去掉 sudo），先把 Cookie 和 UA 换成你自己的：\n<pre>{}</pre>\n\
         或者用 Docker：\n<pre>{}</pre>\n\
         Cookie：在浏览器里登录 bangumi.tv，开发者工具 Network 面板里任一页面请求的 Cookie 请求头；UA 必须来自同一个浏览器。\
         在控制台签发更省事：它会自动填好 UA，帮你把命令拼好。\n\
         不填 Cookie 的探针只检测公开页面，不参与登录态（会告警的那几项）的判定。\n\
         新探针先进入试用期：数据照常记录但不参与判定，24 小时内与其他探针的一致率达到 95% 后自动转正。",
        html_escape(&t.probe),
        html_escape(&install),
        html_escape(&docker)
    )
}

/// A reissued token for a probe that is already set up: the installer keeps
/// everything else on that server, so the plain command is the one to run.
fn rotated(before: &ConsoleProbe, t: &IssuedToken, oauth_shared: bool) -> String {
    let had_cookie = before.online && before.signed_in;
    // A personal API token Bangumi refuses: drop it, the shared grant takes over.
    let clear_api = oauth_shared && before.issues.iter().any(|i| i.reason == "credential" && i.credential != "cookie");
    let install = match (clear_api, t.install.strip_suffix(" bash")) {
        (true, Some(head)) => format!("{head} BGM_API_TOKEN= bash"),
        _ => t.install.clone(),
    };
    let mut out = format!(
        "已重新签发 <code>{}</code> 的令牌。令牌只显示这一次，请妥善保存（也可以删掉这条消息）。\n",
        html_escape(&t.probe)
    );
    out += if before.standing == "disabled" {
        "探针已重新启用，先进入试用期；换上新令牌后恢复上报。\n\n"
    } else if before.has_token {
        "旧令牌已失效，探针换上新令牌才能继续上报。\n\n"
    } else {
        "它原来用的共享密钥暂时仍然有效；换上新令牌后，它才能用你的 Bangumi 授权做 API 检测，并自动更新。\n\n"
    };
    out += &format!(
        "在这个探针原来的服务器上运行（已是 root 可去掉 sudo），Cookie、UA 等其他设置都会保留：\n<pre>{}</pre>\n",
        html_escape(&install)
    );
    if clear_api {
        out += "命令里的 <code>BGM_API_TOKEN=</code> 会清掉服务器上被 Bangumi 拒绝的个人 API 令牌，API 检测改用你的 Bangumi 授权。\n";
    }
    if !had_cookie {
        out += &format!(
            "这个探针还没有检测登录状态：在 <code>bash</code> 前加上 <code>{}</code>（换成你自己的），或者在控制台点「加登录凭据」。\n",
            html_escape(&format!("BGM_COOKIE='{COOKIE_HOLE}' BGM_USER_AGENT='{UA_HOLE}'"))
        );
    }
    out += &format!(
        "用 Docker 的话，删掉旧容器后用新令牌重新运行，原来的其他 <code>-e</code> 参数（Cookie、UA 等）要照旧带上：\n<pre>{}</pre>",
        html_escape(&t.docker)
    );
    out
}

async fn list(app: &App, op: &OperatorRow) -> Result<String, probes::Error> {
    let now = now();
    let rows = app.store.console_probes(Some(op.id)).await?;
    if rows.is_empty() {
        return Ok("还没有探针。用 /new 名称 地区 新建一个。".into());
    }
    let mut out = format!("<b>{}</b> 的探针：\n", html_escape(&op.slug));
    for p in rows {
        let p = probes::to_console(app, p, now);
        let seen = match (p.last_seen, p.online) {
            (0, _) => "尚未上报".to_string(),
            (_, true) => "在线".to_string(),
            (t, false) => format!("离线，最后上报 {}", moment(t, now)),
        };
        let standing = match p.standing.as_str() {
            "probation" => " · 试用期",
            "disabled" => " · 已停用",
            _ => "",
        };
        let version = p.version.map(|v| format!(" · v{v}")).unwrap_or_default();
        let agree = p.agreement.map(|a| format!(" · 一致率 {:.1}%", a * 100.0)).unwrap_or_default();
        let auth = match (p.online, p.signed_in) {
            (true, true) => " · 登录态检测中",
            (true, false) => " · ⚠️ 仅公开页面（没有 Cookie）",
            _ => "",
        };
        out += &format!(
            "\n• <code>{}</code> [{}] {seen}{standing}{auth}{}{agree}",
            html_escape(&p.name),
            html_escape(&p.region),
            html_escape(&version)
        );
        for i in p.issues.iter().filter(|i| i.reason == "credential") {
            out += &format!("\n  ⚠️ 凭证失效：{}", html_escape(&i.component));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_parse() {
        assert_eq!(parse("/new tokyo jp"), Some(("new".into(), vec!["tokyo", "jp"])));
        assert_eq!(parse("/new jp"), Some(("new".into(), vec!["jp"])));
        assert_eq!(parse("/Probes@bgm_status_bot"), Some(("probes".into(), vec![])));
        assert_eq!(parse("hello"), None);
        assert_eq!(parse("   "), None);
    }

    #[test]
    fn rotation_keeps_the_servers_settings() {
        use bgs_proto::console::{ConsoleProbe, IssuedToken, ProbeIssue};
        let t = IssuedToken {
            probe: "bob-hk".into(),
            region: "hk".into(),
            token: "bgsp_x".into(),
            install: "curl -fsSL https://x/install-probe.sh | sudo PROBE_TOKEN=bgsp_x bash".into(),
            env: "PROBE_TOKEN=bgsp_x\n".into(),
            docker: "docker run -d -e PROBE_TOKEN=bgsp_x img".into(),
            issued_at: 1,
        };
        let api_refused =
            ProbeIssue { component: "api".into(), reason: "credential".into(), credential: "bearer".into() };
        // A legacy probe with a cookie and a refused API token, operator sharing OAuth.
        let legacy = ConsoleProbe { online: true, signed_in: true, issues: vec![api_refused], ..Default::default() };
        let m = super::rotated(&legacy, &t, true);
        assert!(m.contains("PROBE_TOKEN=bgsp_x BGM_API_TOKEN= bash"), "{m}");
        assert!(m.contains("共享密钥暂时仍然有效") && !m.contains("&lt;Cookie&gt;"), "{m}");
        // Without a shared grant the API token stays.
        assert!(!super::rotated(&legacy, &t, false).contains("BGM_API_TOKEN="));
        // A token probe without a cookie is pointed at the credentials.
        let guest = ConsoleProbe { online: true, has_token: true, ..Default::default() };
        let m = super::rotated(&guest, &t, true);
        assert!(m.contains("旧令牌已失效") && m.contains("&lt;Cookie&gt;") && !m.contains("BGM_API_TOKEN="), "{m}");
    }
}
