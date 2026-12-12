# 贡献一个探针节点 / Contributing a Probe Node

欢迎把你的服务器加入 Bangumi Status，作为一个探针节点。多一个地区的视角，多数票判定就更可靠，也能更快发现某个地区的网络异常。

Extra vantage points make the quorum more reliable and surface regional outages faster. What matters most is the main sites' signed-in pages, so a probe needs a Bangumi login cookie, one token and one command.

---

## 上手 / Quick Start

1. 打开 **https://bgm-status.ry.mk/console** ，用 Bangumi 账号登录，选服务器所在的地区，点「新建探针」。名称可以留空，会自动取 `<你的前缀>-jp-1` 这样的名字。
2. **填上登录凭据**：在同一个浏览器里登录 https://bangumi.tv ，把 Cookie 粘贴到控制台（怎么复制见下文）。User-Agent 控制台会自动填好。
3. 复制控制台拼好的命令，在服务器上以 root 运行（Linux amd64 / arm64）：

   ```bash
   curl -fsSL https://bgm-status.ry.mk/install-probe.sh | sudo PROBE_TOKEN=bgsp_... BGM_COOKIE='...' BGM_USER_AGENT='...' bash
   ```

   或者用 Docker：

   ```bash
   docker run -d --name bgs-probe --restart unless-stopped -e PROBE_TOKEN=bgsp_... -e 'BGM_COOKIE=...' -e 'BGM_USER_AGENT=...' ghcr.io/maho0x/bangumi-status-probe:latest
   ```

4. 控制台里显示「已上线，正在检测登录状态」就完成了。新探针先进入**试用期**：数据照常记录但不参与判定，24 小时内与其他探针的一致率达到 95% 后自动转正。

令牌本身就对应这个探针和它的地区，不用再填探针 ID、地区或聚合器地址。令牌只显示一次；丢了或泄露了，在控制台点「重新签发」即可，旧令牌立即失效。

地区是服务器**实际所在国家**的 ISO 3166-1 两位代码（`jp`、`us`、`de`、`sg`、`hk`……），不能填 `eu` 这类大区。中国大陆（`cn`）的节点只记录数据，不参与投票。

---

## 登录凭据 / Credentials

告警看的是 bgm.tv 和 bangumi.tv **登录后**的页面能不能用，只有带 Cookie 的探针才检测这两项、参与它们的判定。请使用**你自己的** Bangumi 账号：

- **`BGM_COOKIE`**：在浏览器里登录 https://bangumi.tv ，按 F12 打开开发者工具 → **Network**（网络）→ 刷新页面 → 点第一个请求，在请求头（Request Headers）里把 `Cookie` 的值整行复制下来，其中应当有 `chii_auth`。浏览器导出的 JSON 也可以，放在 `BGM_COOKIE_JSON`。
- **`BGM_USER_AGENT`**：**必须和复制 Cookie 的那个浏览器一致**，否则 Bangumi 可能拒绝这个登录状态。控制台会自动填入你当前浏览器的 UA。

控制台只在你的浏览器里把凭据拼进命令，不会把它们发到服务器；探针也只拿它们请求 Bangumi，不会上报。

已经在运行、但还没有 Cookie 的探针，在控制台的探针列表里点「加登录凭据」，或者直接带上凭据把安装命令再运行一次（令牌和其他设置会保留）：

```bash
curl -fsSL https://bgm-status.ry.mk/install-probe.sh | sudo BGM_COOKIE='...' BGM_USER_AGENT='...' bash
```

用 Docker 的话，在 `docker run` 里加上 `-e 'BGM_COOKIE=...' -e 'BGM_USER_AGENT=...'` 后重建容器。命令里留着 `...` 或 `<Cookie>` 这类占位符时，安装脚本会拒绝运行。

API 的登录检测不需要另外准备令牌：控制台的「把我的 Bangumi 授权交给我的探针」对新运营者默认开启，服务器会把你登录时的 OAuth 令牌下发给你自己的探针，并自动续期。关掉它的话，可以改用 `BGM_API_TOKEN`（在 https://next.bgm.tv/demo/access-token 创建）。

实在不方便提供 Cookie 的话，探针也能只检测公开页面运行，控制台会把它标成「仅公开页面」。之后随时可以补上。

如果某个探针的凭证持续被拒绝，而其他探针在同一检测上一切正常，系统会判定凭证失效，暂停它在相关检测上的投票，并通知你。换了凭证或检测恢复成功后，会自动恢复投票。

---

## Telegram 机器人

在控制台点「绑定 Telegram」，把 `/start <绑定码>` 发给机器人。探针离线超过 10 分钟或恢复、凭证被拒、版本过旧、试用期结束时，机器人会私信你。在机器人里也能管理探针：`/probes`、`/new 地区`、`/rotate 名称`、`/remove 名称`、`/mute`、`/unmute`。

---

## 运行与维护 / Operations

- **日志**：`journalctl -u bangumi-probe -f`，Docker 用 `docker logs -f bgs-probe`。
- **更新**：systemd 安装的探针会自动更新，只安装用发布密钥签名的版本（公钥编译在探针里，聚合器无法让它运行未签名的代码）。要关掉，在安装命令前加 `AUTO_UPDATE=false`。容器不会自我更新：有新版本时控制台和机器人会提醒你，`docker pull` 后重建容器。
- **改设置**：再运行一次安装命令，只带要改的变量；设为空值则删除这一项（例如 `BGM_API_TOKEN=`）。原来的程序、配置和 unit 另存为 `*.prev`。
- **试运行**：`/opt/bangumi-status/probe --once` 执行一轮检测，打印将要上报的内容后退出，不上报。
- **安装位置**：程序在 `/opt/bangumi-status/probe`，配置在 `/etc/bangumi-status/probe.env`（权限 600），服务是 `bangumi-probe.service`。服务以 `DynamicUser` 运行在完整的 systemd 沙箱里，唯一可写的目录是存放更新的 `/var/lib/bangumi-probe`。

**卸载**：

```bash
sudo systemctl disable --now bangumi-probe.service
sudo rm -f /etc/systemd/system/bangumi-probe.service
sudo rm -rf /opt/bangumi-status /etc/bangumi-status /var/lib/bangumi-probe
sudo systemctl daemon-reload
```

然后在控制台停用这个探针，它的令牌会被吊销。

---

## 旧版探针和令牌 / Legacy Probes

以前由维护者手工分发的 `INGEST_SECRET` 令牌和旧版 Go 探针（v1 协议）继续有效，但它们需要显式设置 `PROBE_ID` 和 `REGION`。在旧探针的服务器上运行一次 `curl -fsSL https://bgm-status.ry.mk/install-probe.sh | sudo bash`，就能原地换成新探针并保留全部设置，之后自动更新。新的错误页识别和凭证健康检查只对新探针生效。维护者也可以把旧探针转到你的运营者账号下，你在控制台「重新签发」后，在原来的服务器上运行它给出的命令，就换成了专属令牌（OAuth 授权只下发给使用专属令牌的探针）。原来的 Cookie 和 UA 会保留；如果旧的 `BGM_API_TOKEN` 已被 Bangumi 拒绝，勾选「清除」，API 检测就改用你的授权。换上之前，旧进程仍用共享密钥上报，控制台会显示出来。

## 安全 / Security

- 每个令牌只能代表它所属的探针上报，服务器只保存令牌的 SHA-256。
- `BGM_COOKIE` 和 `BGM_API_TOKEN` 只在你的服务器上使用，不会上报：上报的只有状态码、耗时和匹配到的错误页签名。
- 共享的 OAuth 令牌在服务器上用 ChaCha20-Poly1305 加密保存，只下发给你自己的、使用专属令牌的探针，随时可以在控制台关闭。
- 代码开源，检测逻辑在 `crates/probe/src/check.rs`，安装脚本是 `scripts/setup-probe.sh`（`/install-probe.sh` 提供的就是它）。
