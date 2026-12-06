# Bangumi Status

独立的 Bangumi 可用性监控系统，从多个地区的探针节点并发检测 bgm.tv、bangumi.tv 及 Bangumi API 的可用状态，聚合结果后展示在状态页面并通过 Telegram / QQ 群推送告警。

An independent availability monitor for [Bangumi](https://bgm.tv), probing bgm.tv, bangumi.tv, next.bgm.tv/p1, and api.bgm.tv from multiple geographic regions.

---

## 架构 / Architecture

```
[probe @ region A] ──┐
[probe @ region B] ──┼──► [aggregator] ──► PostgreSQL
[probe @ region C] ──┘         │
                                ├──► Status Page (SPA)
                                ├──► JSON / Atom API
                                ├──► Telegram notifications
                                └──► QQ group notifications
```

两个二进制文件共享 `internal/` 包：

- **`cmd/aggregator`** — 中心 HTTP 服务器，接收探针上报、存入 PostgreSQL、服务前端 SPA 和 JSON/Atom API、发送 Telegram / QQ 群告警。
- **`cmd/probe`** — 轻量探针，部署在各远端节点，每 60 秒执行一次检测并 POST 结果到聚合器。

Two binaries sharing the `internal/` packages:

- **`cmd/aggregator`** — Central HTTP server. Receives probe results, stores them in PostgreSQL, serves the SPA frontend and JSON/Atom APIs, and sends Telegram / QQ group notifications on outages.
- **`cmd/probe`** — Lightweight agent deployed to remote hosts. Checks all components every 60 s and POSTs results to the aggregator's `/api/ingest`.

## 功能 / Features

- 多区域探针，基于**动态 2/3 多数仲裁**防止单点误报
- 同时检测 Guest（公开访问）和 Auth（需登录）两种状态
- 延迟 >5s 标记为 Degraded，无响应标记为 Down
- 30 天历史正常率图表 + 14 天事件列表
- Atom Feed 订阅
- 中英双语 UI，每 30 秒自动刷新
- Telegram 机器人告警（连续 2 次异常后触发，含固定状态消息）
- QQ 群告警（QQ 官方机器人，规则同 Telegram；只发故障/恢复，不含日报和固定状态消息）
- 在线人数图表（从 bangumi.tv 抓取）

Multi-region probes with a **dynamic 2/3-majority quorum** (ceil(2/3 × active probes), min 2) to eliminate false positives. Detects both Guest and Authenticated access. 30-day uptime history, 14-day incident list, Atom feed, bilingual UI, and Telegram / QQ group alerts.

## 快速开始 / Getting Started

### 前置依赖 / Prerequisites

- Go 1.25+
- Node.js 22+（仅构建前端 / frontend build only）
- PostgreSQL 14+

### 编译 / Build

```bash
bash deploy/build.sh
# 先构建前端 (web/, Svelte 5 + Vite) 再交叉编译；前端会嵌入聚合器二进制
# Builds the frontend (web/, Svelte 5 + Vite) first, then cross-compiles; the site is embedded in the aggregator
# 输出 / outputs: dist/aggregator-linux-amd64, dist/probe-linux-amd64, dist/probe-linux-arm64

go test ./...            # 测试 / tests
cd web && npm run dev    # 前端开发服务器 / frontend dev server (proxies /api → :8080)
```

### 部署聚合器 / Deploy Aggregator

1. 将 `dist/aggregator-linux-amd64` 复制到服务器

2. 创建环境变量文件 `/etc/bangumi-status/aggregator.env`：

```env
INGEST_SECRET=<长随机字符串 / long random string>
DB_DSN=postgres://user:pass@localhost:5432/bangumi_status?sslmode=disable

# 可选 / optional
TELEGRAM_BOT_TOKEN=<bot token>
TELEGRAM_CHAT_ID=<chat id>

# QQ 群告警（QQ 官方机器人）/ QQ group alerts via the official QQ bot — see below
QQ_BOT_APPID=<AppID>
QQ_BOT_SECRET=<AppSecret>
QQ_GROUP_OPENID=<group_openid>

# 第三方探针 token：每个第三方一个 token，绑定一个 PROBE_ID 前缀
# 格式：token:prefix;token2:prefix2
# 第三方上报时 PROBE_ID 必须以分配给他的前缀开头，可在前缀内自由命名
# Per-operator tokens for third-party nodes — bound to a probe-id prefix
INGEST_SECRETS=tok_aaa:alice-;tok_bbb:bob-
```

3. 参考 `deploy/aggregator.service` 配置 systemd 服务

### QQ 群告警 / QQ Group Alerts

使用 [QQ 官方机器人](https://q.qq.com)。发群消息需要 `group_openid`（不是群号），它只会出现在事件回调里，所以要先接好回调、拿到 ID，再启用告警：

1. 在开放平台创建机器人，把聚合器服务器的公网出口 IP 加入 IP 白名单。`aggregator.env` 先只填 `QQ_BOT_APPID` 和 `QQ_BOT_SECRET`，然后部署。此时告警还没有启用，但 `POST /api/qqbot/callback` 已经可以接收回调。
2. 在开放平台的回调配置里填写 `https://<你的域名>/api/qqbot/callback`，订阅群事件（`GROUP_AND_C2C_EVENT`）。保存时平台会验证这个地址。
3. 把机器人拉进目标群，或者在群里 @ 它。聚合器会把 `group_openid` 写进日志：`journalctl -u bangumi-aggregator | grep group_openid`。
4. 把它填进 `QQ_GROUP_OPENID`，重启服务。日志出现 `qq notifications enabled` 就表示已启用。

说明：
- 回调接口会校验签名，但只写日志，从不根据事件做任何操作。
- 消息里的域名写成全角点（`bgm．tv`），因为平台会拒发带有未报备域名的消息。
- 机器人上线审核通过之前，只能在沙箱群里使用。

Uses the official QQ bot. Group messages need a `group_openid`, which only appears in event callbacks:

1. Deploy with `QQ_BOT_APPID` and `QQ_BOT_SECRET` only, with the server's egress IP whitelisted on the platform.
2. Point the bot's callback URL at `/api/qqbot/callback`.
3. Add the bot to the group, or @ it there, and read `group_openid` from the aggregator log.
4. Set `QQ_GROUP_OPENID` and restart.

The bot posts outage/recovery alerts only (no daily report or pinned summary), using the same debounce and alert rules as Telegram.

### SnowLuma / OneBot 群告警

也可通过已登录 QQ 的 [SnowLuma](https://snowluma.github.io/zh/docs/guide/configuration) 接入群聊。在目标群里 @ 这个 QQ 账号，机器人会引用消息回复实时登录检查状态和状态页面网址；没有近期探针数据时显示未知。也可由 SnowLuma 在群里推送主站认证端点的中断和恢复，启用方法见下文。

在聚合器的 `aggregator.env` 中配置：

```ini
ONEBOT_HTTP_URL=http://127.0.0.1:13000
ONEBOT_ACCESS_TOKEN=<SnowLuma 的 HTTP accessToken>
ONEBOT_GROUP_ID=<普通 QQ 群号，不是 group_openid>
ONEBOT_ADMIN_CHAT_ID=<掉线提醒接收者的 Telegram chat id>
```

`ONEBOT_HTTP_URL` 与 `ONEBOT_ACCESS_TOKEN` 必须一起配置。暂不填 `ONEBOT_GROUP_ID` 时只监控连接，便于先完成 QQ 登录。管理员提醒复用 `TELEGRAM_BOT_TOKEN`，每分钟检查 `get_status` 的 `online` / `good` 和目标群信息（已配置群号时），连续两次异常或恢复各通知一次；发送失败则下轮重试。管理员须先与该 Telegram bot 开始聊天。`deploy/onebot-mentions.mjs` 是群消息监听程序，连接账号级 OneBot WebSocket、调用状态 API，并用 OneBot HTTP 发送回复；只响应目标群内直接 @ 机器人自身的消息。设置 `ALERT_STATE` 为容器内可写的持久卷文件路径，即可开启主动告警。只有两次连续轮询观察到同一端点中断才会推送，恢复则需要所有受影响端点重新获得更新的正常结果。已有群告警会从该文件恢复。使用 SnowLuma 推送时，在聚合器的 `aggregator.env` 中移除 `QQ_GROUP_OPENID`，避免同一事件发给两个 QQ 机器人。

OneBot、WebUI 和 noVNC 端口只绑定 VPS 回环地址。跨机器时使用 SSH 隧道；`deploy/onebot-tunnel.service` 是现有部署的模板，安装为 `bangumi-onebot-tunnel.service`。更换服务器时修改其主机、端口与转发配置；私钥和已核验的主机公钥分别放在 `/etc/bangumi-status/snowluma.key`（600）和 `snowluma.known_hosts`。建议给隧道单独的 SSH key，只允许转发目标端口。故障时检查：

```bash
systemctl status bangumi-onebot-tunnel
journalctl -u bangumi-onebot-tunnel -n 30
journalctl -u bangumi-aggregator --since '10 minutes ago'
```

当前 SnowLuma 在 VPS 的 `/opt/snowluma` 下通过 Compose 持久运行。需要重新登录时，用 SSH 转发 VPS 的 `16081`（noVNC）和 `15099`（WebUI）到自己的电脑。QQ 的网络设置指向容器内 `127.0.0.1:1080`，由 `qq-proxy` 转发到需要认证的 SOCKS5 上游；代理凭证保存在 VPS 的 `proxy.secret`（600），不进入仓库。

登录后核对账号级 `onebot_<QQ号>.json` 的 HTTP token（可能覆盖全局 `onebot.json`），同步到聚合器，再通过 `get_group_list` 确认目标群号。未登录或掉线时群通知无法发送，SnowLuma 监听程序会在下轮状态仍符合条件时重试。

### 部署探针 / Deploy Probe

探针会把主站返回的 Chobits 数据库连接错误判定为中断，即使 HTTP 状态码为 200。一般的登录标记缺失仍保留为无有效数据。升级探针二进制后即可识别该错误，上报格式兼容旧版探针。探针接受 `BGM_COOKIE` 或浏览器导出的 `BGM_COOKIE_JSON`。只需检查两个主站认证端点时，使用 `probe -main-auth-only`，并配置 Cookie。每轮的两个请求至少间隔一秒。

1. 将 `dist/probe-linux-amd64`（或 arm64）复制到探针主机

2. 创建环境变量文件 `/etc/bangumi-status/probe.env`：

```env
PROBE_ID=tokyo-1
REGION=jp
AGG_URL=https://your-domain.example/api/ingest
INGEST_SECRET=<与聚合器相同 / same as aggregator>

# 检测登录状态需要 / required for Auth checks
BGM_COOKIE=<bangumi cookie string>
BGM_API_TOKEN=<bangumi API token>
BGM_USER_AGENT=Mozilla/5.0 ...
```

3. 参考 `deploy/probe.service` 配置 systemd 服务

### 使用部署脚本 / Using Deploy Scripts

```bash
# 部署聚合器
bash deploy/deploy-aggregator.sh

# 部署探针到远端主机
bash deploy/deploy-probe.sh <ssh-host> <probe-id> <region> [arch]
# 例如 / e.g.:
bash deploy/deploy-probe.sh my-server tokyo-1 jp amd64

# 一键构建并部署所有节点
INGEST_SECRET=... bash deploy/deploy-all.sh
```

## API

| Method | Path | Description |
|--------|------|-------------|
| `POST` | `/api/ingest` | Probe ingestion (Bearer token required) |
| `GET` | `/api/status` | Current status. `none` means recent probes could not confirm the component status. |
| `GET` | `/api/probes` | Registered probe list |
| `GET` | `/api/health` | Store stats |
| `GET` | `/api/feed.atom` | Atom feed (last 50 incidents) |
| `GET` | `/api/incidents` | Archived incident history (`from`/`to` unix bounds, or `months`) |
| `POST` | `/api/qqbot/callback` | QQ bot webhook (only when `QQ_BOT_SECRET` is set; logs `group_openid`) |
| `GET` | `/` | SPA frontend |

## 贡献探针节点 / Contributing a Probe Node

欢迎贡献你自己的服务器作为探针节点！详细步骤见 [CONTRIBUTING-PROBE.md](CONTRIBUTING-PROBE.md)。

第三方节点使用各自的 Bangumi 账号凭据和独立的 ingest token，可单独吊销。如不愿意提供凭据，也可以以 guest-only 模式运行（仅检测公开页面）。

Want to contribute a probe node? See [CONTRIBUTING-PROBE.md](CONTRIBUTING-PROBE.md). Third-party nodes use their own Bangumi credentials and a per-probe ingest token, or can run in guest-only mode without any credentials.

## License

MIT
