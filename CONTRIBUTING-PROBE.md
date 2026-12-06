# 贡献一个探针节点 / Contributing a Probe Node

欢迎把你的服务器加入 Bangumi Status，作为一个探针节点。多一个地区的视角，多数票判定就更可靠，也能更快发现某个地区的网络异常。

We welcome third-party probe nodes. Extra vantage points make the quorum more reliable and surface regional outages faster. Everything below is self-service: sign in with Bangumi, issue a token, run the probe.

---

## 流程 / Overview

1. 打开 **https://bgm-status.ry.mk/console** ，用 Bangumi 账号登录。
2. 新建探针：填名称和地区，拿到这个探针专用的令牌。
3. 在服务器上用 Docker 或 `scripts/setup-probe.sh` 运行探针。
4. 新探针先进入**试用期**，数据照常记录，但不参与判定。24 小时内与其他探针的一致率达到 95% 后自动转正。

登录后系统会给你分配一个运营者前缀（默认是你的 Bangumi 用户名），探针 ID 的格式是 `<前缀>-<名称>`，例如 `alice-tokyo`。每个令牌只能代表它所属的那个探针上报数据，泄露后在控制台里一键重新签发即可，不影响其他人。

`REGION` 必须是节点**实际所在国家**的 ISO 3166-1 alpha-2 代码（两个小写字母），如 `jp`、`us`、`de`、`sg`、`hk`、`tw`、`kr`、`gb`，不能填 `eu`、`asia` 这类大区。中国大陆（`cn`）的节点只记录数据，不参与投票。

### Telegram 机器人

在控制台点「绑定 Telegram」，把 `/start <绑定码>` 发给机器人。之后遇到以下情况，机器人会私信你：

- 探针超过 10 分钟没有上报，以及恢复上报时
- 探针的登录凭证被站点拒绝，而其他探针正常
- 探针版本过旧，或者仍在用 v1 协议
- 探针结束试用期

在机器人里也能直接管理探针：`/probes`、`/new 名称 地区`、`/rotate 名称`、`/remove 名称`、`/mute`、`/unmute`。

---

## 凭据 / Bangumi Credentials

登录态检测需要 Bangumi 凭据。**请使用你自己的账号**，不要向维护者索要。不提供凭据也可以运行，见下文的 guest-only 模式。

> Use **your own** Bangumi account. Credentials stay on your server; only check results (status code, timings, matched error signatures) are reported.

- **`BGM_COOKIE`**：在浏览器里登录 https://bangumi.tv ，打开 DevTools 的 **Network** 面板，点任意一个页面请求，把 `Cookie:` 请求头的值整行复制下来。也可以填浏览器导出的 JSON，放在 `BGM_COOKIE_JSON`。
- **`BGM_USER_AGENT`**：**必须和导出 cookie 的那个浏览器一致。**
- **`BGM_API_TOKEN`**：在 https://next.bgm.tv/demo/access-token 创建。也可以不填，改在控制台打开「把我的 Bangumi 授权交给我的探针」：服务器会把你登录时授权的 OAuth 令牌下发给你自己的探针，并自动续期，不会再因为令牌过期导致 API 登录检测失败。

**guest-only 模式**：三项都不填时，探针只检测公开页面。这种节点在公开页面的多地判定里同样有用。

如果某个探针的凭证持续被拒绝，而其他探针在同一检测上一切正常，系统会判定这份凭证失效，暂停它在相关检测上的投票，并通知你。更换凭证或者检测恢复成功后，会自动恢复投票。

---

## 安装 / Install

### Docker

控制台新建探针后会给出完整的命令，大致如下：

```bash
docker run -d --name bgs-probe --restart unless-stopped \
  -e PROBE_ID=alice-tokyo -e REGION=jp \
  -e AGG_URL=https://bgm-status.ry.mk \
  -e PROBE_TOKEN=bgsp_... \
  -e BGM_COOKIE='chii_auth=...; chii_sid=...' \
  -e BGM_USER_AGENT='<你的浏览器 UA>' \
  ghcr.io/maho0x/bangumi-status-probe:latest
```

容器里的探针不会自我更新。有新版本时控制台和机器人会提醒你，执行 `docker pull` 后重建容器即可。查看日志：`docker logs -f bgs-probe`。

### systemd

在目标服务器上以 root 运行。脚本会下载最新的发布版并校验 SHA-256：

```bash
curl -fsSLO https://raw.githubusercontent.com/maho0x/bangumi-status/main/scripts/setup-probe.sh
sudo PROBE_ID=alice-tokyo REGION=jp PROBE_TOKEN=bgsp_... \
  BGM_COOKIE='chii_auth=...; chii_sid=...' BGM_USER_AGENT='<你的浏览器 UA>' \
  bash setup-probe.sh
```

脚本会：

- 把探针安装到 `/opt/bangumi-status/probe`
- 把配置写入 `/etc/bangumi-status/probe.env`（权限 600）
- 安装并启动 `bangumi-probe.service`

服务以 `DynamicUser` 运行，也就是一个没有固定 UID 的临时非特权用户，并启用了完整的沙箱：`ProtectSystem=strict`、`MemoryDenyWriteExecute`、`RestrictAddressFamilies=AF_INET AF_INET6`、`CapabilityBoundingSet=` 等。唯一可写的目录是 `StateDirectory`（`/var/lib/bangumi-probe`），用来存放自动更新下载的新版本。

**自动更新**：探针只安装用发布密钥签名的版本，公钥编译在探针二进制里。聚合器只负责告诉探针去哪里下载新版本，它无法让探针运行未签名的代码。要关闭自动更新，在 `probe.env` 里加一行 `AUTO_UPDATE=false`。

**升级旧探针**：旧的 Go 探针（v1 协议）不会自己更新，需要手动换装一次，之后就会自动更新。在已经装有探针的服务器上再运行一次脚本即可，不用带任何参数：`probe.env` 里的设置和服务的启动参数（如 `-main-auth-only`）都会保留，旧的程序、配置和 unit 另存为 `*.prev`。

```bash
curl -fsSL https://raw.githubusercontent.com/maho0x/bangumi-status/main/scripts/setup-probe.sh | sudo bash
```

命令行里给出的变量会覆盖原有设置，设为空值则删除这一项。例如换成控制台签发的专属令牌，同时去掉已经失效的 API 令牌：

```bash
curl -fsSL https://raw.githubusercontent.com/maho0x/bangumi-status/main/scripts/setup-probe.sh \
  | sudo PROBE_TOKEN=bgsp_... BGM_API_TOKEN= bash
```

查看日志：

```bash
journalctl -u bangumi-probe -f
```

只想试一下、不上报数据：`/opt/bangumi-status/probe --once` 会执行一轮检测，打印将要上报的内容后退出。

---

## 卸载 / Uninstall

```bash
sudo systemctl disable --now bangumi-probe.service
sudo rm -f /etc/systemd/system/bangumi-probe.service
sudo rm -rf /opt/bangumi-status /etc/bangumi-status /var/lib/bangumi-probe
sudo systemctl daemon-reload
```

然后在控制台停用这个探针，它的令牌会被吊销。

---

## 旧版令牌 / Legacy Tokens

以前由维护者手工分发的 `INGEST_SECRET` 令牌（绑定某个探针 ID 前缀）继续有效，旧版 Go 探针使用的 v1 协议也继续接受。维护者可以在控制台把这些探针转到你的运营者账号下，之后就能在控制台里查看它们的状态、接收通知，并为它们「轮换令牌」，换成专属令牌。共享 OAuth 授权只下发给使用专属令牌的探针。建议按上文「升级旧探针」换用新探针：新的错误页识别和凭证健康检查只对 v2 探针生效。

## 安全 / Security

- 每个令牌只能代表它所属的探针上报。服务器只保存令牌的 SHA-256。
- `BGM_COOKIE` 和 `BGM_API_TOKEN` 只在你的服务器上使用，不会上报给聚合器。
- 选择共享 OAuth 授权时，令牌在服务器上用 ChaCha20-Poly1305 加密保存，只下发给你自己的、使用专属令牌的探针。随时可以在控制台关闭。
- 代码开源，探针的检测逻辑在 `crates/probe/src/check.rs`。
