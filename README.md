# Bangumi Status

独立的 Bangumi 可用性监控系统，从多个地区的探针节点并发检测 bgm.tv、bangumi.tv 及 Bangumi API 的可用状态，聚合结果后展示在状态页面并通过 Telegram / QQ 群推送告警。

An independent availability monitor for [Bangumi](https://bgm.tv), probing bgm.tv, bangumi.tv, next.bgm.tv/p1, and api.bgm.tv from multiple geographic regions.

---

## 架构 / Architecture

```
[probe v2 @ region A] ──┐  GET /api/v2/probe/plan（目标、错误页签名、新版本）
[probe v2 @ region B] ──┼─ POST /api/v2/probe/report（原始事实）
[probe v1 @ region C] ──┘  POST /api/ingest（旧协议，继续接受）
                              │
                              ▼
                        [aggregator] ──► PostgreSQL
                              │  证据分类 → 凭证健康 → 分类别多数票 → 带滞回的状态机
                              ├──► 状态页 (SPA) / JSON / Atom / SSE
                              ├──► 通知 outbox ──► Telegram 频道 · QQ 官方 · OneBot · 管理员 · 运营者私信
                              └──► /console（Bangumi 登录的探针自助管理）+ Telegram 机器人
```

Rust 工作区（`crates/`）：

- **`bgs-aggregator`** — 中心服务：接收探针上报，判定状态，存入 PostgreSQL，提供前端与 API，发送通知，承载运营者控制台。
- **`bgs-probe`** — 薄探针：从聚合器拉取检测计划，只上报原始观测（状态码、耗时、错误类别、命中的错误页签名）。判定在服务端完成，所以新增一种错误页不用重新部署探针。支持签名校验的自动更新。
- **`bgs-core`** — 纯逻辑：监测目标、证据分类、多数票、凭证健康、事件状态机、通知文案。
- **`bgs-proto`** — 线上协议与 API 类型（经 ts-rs 生成前端的 `web/src/lib/api-types.ts`）。
- **`bgs-tools`** — 离线工具：`replay`、`import-incidents`、`gen-ts`、发布签名。

The aggregator classifies raw probe observations into evidence, sets aside probes whose credentials the site keeps refusing while others succeed, applies a per-class 2/3 quorum, and runs one hysteresis state machine per component. Incidents and their events are written on transition and are the single source of truth for the page, the archive and every notification channel.

## 功能 / Features

- 多地区探针，**动态 2/3 多数票**（`max(2, ceil(2/3 × 合格探针数))`），防止单点误报
- 同时检测 Guest（公开访问）和 Auth（登录态）
- 事件滞回：连续两次评估异常才开启事件，健康持续 3 分钟才结束，10 分钟内复发会重新打开同一事件
- 延迟单独判定：多个探针的中位响应时间持续超过 5 秒才标记为慢，不再算作故障
- 探针凭证健康：某个探针的凭证被拒而其他探针正常时，暂停它的相关投票并通知运营者
- 服务端下发的错误页签名（例如 HTTP 200 的 Chobits 数据库错误页）
- 30 天正常率、事件存档、Atom 订阅、中英双语，状态页通过 SSE 实时更新
- Telegram 频道（合并编辑、置顶摘要、北京时间零点日报）、QQ 官方机器人、SnowLuma / OneBot，以及管理员和运营者私信。所有消息经同一个 outbox 投递
- 运营者自助：Bangumi 登录、签发和轮换令牌、试用期自动转正、Telegram 机器人
- 探针自动更新（minisign 签名）

## 快速开始 / Getting Started

### 前置依赖 / Prerequisites

- Rust（stable，edition 2024）；交叉编译需要 `cargo-zigbuild` 与 zig（`pip install ziglang cargo-zigbuild`）和两个 `*-unknown-linux-musl` target
- Node.js 22+（前端）
- PostgreSQL 14+

### 编译与测试 / Build & Test

```bash
bash deploy/build.sh
# 先构建前端（web/，Svelte 5 + Vite），再交叉编译静态二进制；前端嵌入聚合器
# outputs: dist/aggregator-linux-amd64, dist/probe-linux-amd64, dist/probe-linux-arm64

cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings
BGS_TEST_DSN=postgres://postgres:pw@127.0.0.1/postgres cargo test --workspace
# 集成测试会为每个用例新建并删除一个数据库，只能指向临时服务器

cd web && npm run check   # svelte-check，不允许警告
cd web && npm run dev     # 开发服务器，把 /api 代理到 :8080
cargo run -p bgs-tools -- gen-ts   # 修改 crates/proto 后重新生成前端类型
```

SQL 在编译期按 `.sqlx/` 离线数据检查（`SQLX_OFFLINE=true`）。改动查询或迁移后，对一个已迁移的开发库执行 `DATABASE_URL=... cargo sqlx prepare --workspace`，并提交 `.sqlx/`。

### 部署聚合器 / Deploy Aggregator

1. 把 `dist/aggregator-linux-amd64` 复制到服务器（或使用 `deploy/deploy-aggregator.sh`）。数据库迁移在启动时自动执行。

2. 创建 `/etc/bangumi-status/aggregator.env`：

```env
DB_DSN=postgres://user:pass@localhost:5432/bangumi_status?sslmode=disable
PUBLIC_URL=https://your-domain.example

# 探针令牌：旧版共享令牌和/或按前缀绑定的第三方令牌（格式 token:prefix;token2:prefix2）。
# 开启控制台后，运营者自己签发的令牌存在数据库里，这两项可以都不填。
INGEST_SECRET=<long random string>
INGEST_SECRETS=tok_aaa:alice-;tok_bbb:bob-

# Telegram：频道告警、置顶摘要和日报；管理员私信（探针凭证、SnowLuma 掉线）
TELEGRAM_BOT_TOKEN=<bot token>
TELEGRAM_CHAT_ID=<channel id>
TELEGRAM_ADMIN_CHAT_ID=<admin chat id>

# 运营者控制台（在 https://bgm.tv/dev/app 注册应用，回调地址填 $PUBLIC_URL/auth/bangumi/callback）
BGM_OAUTH_CLIENT_ID=<App ID>
BGM_OAUTH_CLIENT_SECRET=<App Secret>
ADMIN_BGM_USER_IDS=<你的 Bangumi 数字用户 ID>
APP_SECRET_KEY=<openssl rand -hex 32；加密保存运营者的 OAuth 令牌>
# MAX_PROBES_PER_OPERATOR=5  PROBE_IMAGE=ghcr.io/maho0x/bangumi-status-probe:latest
# TELEGRAM_BOT_COMMANDS=0 关闭机器人私聊命令

# 探针自动更新：发布页里的 probe-release.json
PROBE_RELEASE_URL=https://github.com/maho0x/bangumi-status/releases/latest/download/probe-release.json

# wiki 统计抓取需要登录态
BGM_COOKIE=<cookie>   # 或 BGM_COOKIE_JSON
BGM_USER_AGENT=<UA>

# NOTIFY_DRY_RUN=1：通知只写入 outbox 不发送（影子运行用；同时关闭机器人命令）
```

3. 参考 `deploy/aggregator.service` 配置 systemd 服务。

**同一时间只能有一个开着通知的聚合器。** 两个都开的话，每条 Telegram / QQ 告警都会发两遍。影子实例必须设置 `NOTIFY_DRY_RUN=1`。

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

也可以通过登录了 QQ 的 [SnowLuma](https://snowluma.github.io/zh/docs/guide/configuration) 接入群聊。在目标群里 @ 这个 QQ 账号，聚合器会引用该消息，回复实时登录检查状态和状态页地址；没有近期探针数据时显示未知。SnowLuma 也可以在群里推送主站认证端点的中断与恢复，以及维基小组的新帖。

在 `aggregator.env` 中配置：

```ini
ONEBOT_HTTP_URL=http://127.0.0.1:13000      # 发送消息、健康检查
ONEBOT_WS_URL=ws://127.0.0.1:13001          # 监听群消息里的 @（可选）
ONEBOT_ACCESS_TOKEN=<SnowLuma 的 accessToken>
ONEBOT_GROUP_ID=<普通 QQ 群号，不是 group_openid>
# QQ_ALERT_VIA=auto|onebot|official|both|none
```

- `ONEBOT_HTTP_URL` 和 `ONEBOT_ACCESS_TOKEN` 必须一起配置。`ONEBOT_GROUP_ID` 可以暂时不填，这时只监控连接状态，方便先完成 QQ 登录。
- 群告警走哪个机器人由 `QQ_ALERT_VIA` 决定。默认 `auto`：配置了 `QQ_GROUP_OPENID` 时由官方机器人发，否则由 OneBot 发。同一个事件不会两边都发。
- 管理员掉线提醒发到 `TELEGRAM_ADMIN_CHAT_ID`。聚合器每分钟检查一次 `get_status` 的 `online` / `good` 和目标群信息，连续两次异常或恢复才通知。管理员需要先和这个 Telegram bot 开始过聊天。
- OneBot 发送只做一次：传输出错时不重试，避免群里出现重复消息。

OneBot、WebUI 和 noVNC 端口只绑定在 VPS 的回环地址上，跨机器访问用 SSH 隧道。`deploy/onebot-tunnel.service` 是现有部署用的模板，安装为 `bangumi-onebot-tunnel.service`，它转发 13000（HTTP）和 13001（WebSocket）两个端口，所以 SnowLuma 要把 WebSocket 服务发布在 VPS 的 `127.0.0.1:13001`。更换服务器时修改其中的主机、端口和转发配置。私钥和核验过的主机公钥分别放在 `/etc/bangumi-status/snowluma.key`（权限 600）和 `snowluma.known_hosts`。建议给隧道单独配一把 SSH key，只允许转发这两个端口。排查故障：

```bash
systemctl status bangumi-onebot-tunnel
journalctl -u bangumi-onebot-tunnel -n 30
journalctl -u bangumi-aggregator --since '10 minutes ago'
```

当前 SnowLuma 在 VPS 的 `/opt/snowluma` 下通过 Compose 持久运行。需要重新登录时，用 SSH 把 VPS 的 `16081`（noVNC）和 `15099`（WebUI）转发到自己的电脑。QQ 的网络设置指向容器内的 `127.0.0.1:1080`，由 `qq-proxy` 转发到需要认证的 SOCKS5 上游。代理凭证保存在 VPS 的 `proxy.secret`（权限 600），不进仓库。

登录后核对账号级 `onebot_<QQ号>.json` 里的 token（它可能覆盖全局的 `onebot.json`），把它同步到聚合器，再用 `get_group_list` 确认目标群号。以前在 SnowLuma 主机上运行的 `onebot-mentions.mjs` 监听程序已经并入聚合器，切换后要停掉它，否则同一个 @ 会收到两条回复。

### 部署探针 / Deploy Probe

第三方运营者请看 [CONTRIBUTING-PROBE.md](CONTRIBUTING-PROBE.md)：在 `/console` 登录、签发令牌，再用 Docker 或 `scripts/setup-probe.sh` 安装。

维护者自己的探针用 `deploy/deploy-probe.sh`。它从 `info` 文件读取凭据，把二进制、`probe.env` 和 `deploy/probe.service` 装到目标主机。探针环境变量：

```env
PROBE_ID=wataame-tokyo-1
REGION=jp
AGG_URL=https://your-domain.example
PROBE_TOKEN=<控制台签发的令牌>   # 或旧版 INGEST_SECRET

# 登录态检测（都不填就是 guest-only）
BGM_COOKIE=<cookie>              # 或 BGM_COOKIE_JSON
BGM_API_TOKEN=<token>            # 运营者共享 OAuth 授权时可省略
BGM_USER_AGENT=<与 cookie 来源浏览器一致>
# AUTO_UPDATE=false
```

命令行参数：`--interval 60s` 覆盖服务端下发的检测间隔；`--main-auth-only` 只检测两个主站的登录态，请求间隔至少 1 秒；`--once` 执行一轮检测，打印将要上报的内容后退出。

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

# 从旧数据库 dump 恢复超出保留期的事件历史
psql "$DUMP_DSN" -c "\copy (SELECT ts,probe,region,domain,kind,status,latency_ms,http_code,COALESCE(err,'') FROM checks ORDER BY ts) TO 'checks.csv' CSV"
cargo run -p bgs-tools -- import-incidents checks.csv -o incidents.sql   # 检查后 psql -f 导入
```

## API

| Method | Path | Description |
|--------|------|-------------|
| `POST` | `/api/ingest` | v1 probe ingestion (Bearer token). Wire-compatible with deployed Go probes |
| `GET` | `/api/v2/probe/plan` | v2 probe plan: targets, error signatures, captures, latest release, optional OAuth bearer |
| `POST` | `/api/v2/probe/report` | v2 probe report: raw observations |
| `GET` | `/api/status` | Current status. `none` means recent probes could not confirm the component |
| `GET` | `/api/events` | SSE stream: `status` / `viewers` / `reactions` |
| `GET` | `/api/mini` | Badge summary of bgm.tv + bangumi.tv |
| `GET` | `/api/online`, `/api/traffic` | Series; `?range=24h\|7d\|30d\|all` |
| `GET` | `/api/probes`, `/api/health`, `/api/wiki-stats` | |
| `GET` | `/api/feed.atom` | Atom feed (last 50 non-ok days) |
| `GET` | `/api/incidents` | Archived incidents (`from`/`to` unix bounds, or `months`) |
| `GET`/`POST` | `/api/reactions` | Emoji reactions |
| `POST` | `/api/qqbot/callback` | QQ bot webhook (logs `group_openid` only) |
| `GET` | `/auth/bangumi/login`, `/auth/bangumi/callback`; `POST /auth/logout` | Bangumi OAuth sign-in for operators |
| `*` | `/api/console/*` | Operator console API (session cookie; writes need a same-origin `Origin`) |
| `GET` | `/`, `/stats`, `/history`, `/console` | SPA frontend |

## 贡献探针节点 / Contributing a Probe Node

欢迎贡献你自己的服务器作为探针节点！详细步骤见 [CONTRIBUTING-PROBE.md](CONTRIBUTING-PROBE.md)。

在 https://bgm-status.ry.mk/console 用 Bangumi 账号登录即可自助创建探针，每个探针一个令牌，可以随时轮换。也可以不提供凭据，以 guest-only 模式运行（只检测公开页面）。

Want to contribute a probe node? Sign in at https://bgm-status.ry.mk/console with your Bangumi account and follow [CONTRIBUTING-PROBE.md](CONTRIBUTING-PROBE.md). Each probe gets its own token; nodes without credentials run guest-only.

## License

MIT
