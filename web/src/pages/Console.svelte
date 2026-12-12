<script lang="ts">
  // The probe operator console. Chinese only: operators are the Bangumi
  // community, and the bot speaks Chinese too.
  import { fmtRelative, nowSec } from "../lib/format";
  import type {
    ConsoleProbe,
    IssuedToken,
    LinkCode,
    Me,
    OperatorEntry,
    OutboxEntry,
    SignatureEntry,
  } from "../lib/api-types";

  class ApiError extends Error {
    status: number;
    constructor(status: number, message: string) {
      super(message);
      this.status = status;
    }
  }

  async function api<T = void>(method: string, path: string, body?: unknown): Promise<T> {
    const res = await fetch(path, {
      method,
      headers: body === undefined ? {} : { "content-type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    if (!res.ok) {
      let msg = `HTTP ${res.status}`;
      try {
        msg = (await res.json()).error ?? msg;
      } catch {
        /* not JSON */
      }
      throw new ApiError(res.status, msg);
    }
    return res.status === 204 ? (undefined as T) : res.json();
  }

  let me = $state<Me | null>(null);
  let phase = $state<"loading" | "signed-out" | "ready" | "failed">("loading");
  let probes = $state<ConsoleProbe[]>([]);
  let error = $state("");
  let busy = $state(false);
  let issued = $state<IssuedToken | null>(null);
  let link = $state<LinkCode | null>(null);

  let suffix = $state("");
  let region = $state("");

  async function load() {
    try {
      me = await api<Me>("GET", "/api/console/me");
      probes = await api<ConsoleProbe[]>("GET", "/api/console/probes");
      phase = "ready";
      if (me.operator.admin) loadAdmin();
    } catch (e) {
      phase = e instanceof ApiError && e.status === 401 ? "signed-out" : "failed";
    }
  }
  load();

  /** Runs an action, shows its error, and reloads. */
  async function act(f: () => Promise<void>) {
    if (busy) return;
    busy = true;
    error = "";
    try {
      await f();
      await load();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  const create = (ev: SubmitEvent) => {
    ev.preventDefault();
    act(async () => {
      // An empty name gets the first free <region>-<n>.
      const t = await api<IssuedToken>("POST", "/api/console/probes", { suffix: suffix.trim(), region: region.trim() });
      resetCard();
      issued = t;
      suffix = "";
      region = "";
    });
  };
  const rotate = (p: ConsoleProbe) => {
    const retired = p.standing === "disabled";
    // A probe without a token of its own reports with a legacy shared secret,
    // which stays valid: issuing a token moves it over, nothing is cut off.
    const legacy = !p.has_token && !retired;
    const ask = retired
      ? `重新启用 ${p.name}？会签发新令牌，探针先进入试用期。`
      : legacy
        ? `给 ${p.name} 签发专属令牌？它原来用的共享密钥暂时仍然有效；换上新令牌后，它会用你的 Bangumi 授权做 API 检测，并能自动更新。`
        : `重新签发 ${p.name} 的令牌？旧令牌会立即失效，探针需要换上新令牌。`;
    if (!confirm(ask)) return;
    const before: Rotation = {
      signedIn: p.online && p.signed_in,
      legacy,
      apiRefused: p.issues.some((i) => i.reason === "credential" && i.credential !== "cookie"),
    };
    act(async () => {
      const t = await api<IssuedToken>("POST", `/api/console/probes/${encodeURIComponent(p.name)}/rotate`);
      resetCard();
      rotation = before;
      clearApiToken = before.apiRefused && oauthShared;
      issued = t;
    });
  };
  const retire = (name: string) => {
    if (!confirm(`停用 ${name}？它的令牌会被吊销，不再参与判定；历史数据保留，之后可以重新签发令牌恢复。`)) return;
    act(() => api("DELETE", `/api/console/probes/${encodeURIComponent(name)}`));
  };
  const setting = (s: { muted?: boolean; share_oauth?: boolean }) => act(() => api("POST", "/api/console/settings", s));
  const linkTelegram = () =>
    act(async () => {
      link = await api<LinkCode>("POST", "/api/console/telegram/link");
    });
  const unlinkTelegram = () => act(() => api("POST", "/api/console/telegram/unlink"));
  const logout = () =>
    act(async () => {
      await api("POST", "/auth/logout");
      location.href = "/";
    });

  function copy(text: string) {
    navigator.clipboard?.writeText(text);
  }

  const live = $derived(probes.filter((p) => p.standing !== "disabled").length);

  // Login credentials for the commands below. They only ever live in this
  // page: the commands are put together here and nothing is sent anywhere.
  let cookie = $state("");
  let userAgent = $state(typeof navigator === "undefined" ? "" : navigator.userAgent);
  let guestOnly = $state(false);
  /** Set while the card shows a reissued token: the probe as it was before. */
  type Rotation = { signedIn: boolean; legacy: boolean; apiRefused: boolean };
  let rotation = $state<Rotation | null>(null);
  /** On a reissue, the operator chose to replace the cookie the server keeps. */
  let changeCookie = $state(false);
  /** Add `BGM_API_TOKEN=` so the installer drops the server's personal token. */
  let clearApiToken = $state(false);
  const oauthShared = $derived(!!me && me.operator.share_oauth && me.oauth_stored);
  /** The existing probe whose "add credentials" card is open. */
  let credsFor = $state<string | null>(null);

  /** A cookie as copied from DevTools: drops a "Cookie:" prefix and line breaks. */
  const cleanCookie = (s: string) => s.replace(/^\s*cookie:\s*/i, "").replace(/\s*[\r\n]+\s*/g, " ").trim();
  const cookieValue = $derived(cleanCookie(cookie));
  const uaValue = $derived(userAgent.trim());
  const hasCreds = $derived(cookieValue !== "" && uaValue !== "");
  const cookieLooksWrong = $derived(cookieValue !== "" && !/(^|;\s*)chii_auth=/.test(cookieValue));
  /** Single-quotes `s` for a POSIX shell. */
  const shq = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;
  const credsEnv = $derived(`BGM_COOKIE=${shq(cookieValue)} BGM_USER_AGENT=${shq(uaValue)}`);
  const credsDocker = $derived(`-e ${shq(`BGM_COOKIE=${cookieValue}`)} -e ${shq(`BGM_USER_AGENT=${uaValue}`)}`);
  // Rerunning the installer on the probe's server keeps its cookie and UA.
  const keepsCookie = $derived(!!rotation?.signedIn && !changeCookie);
  const showCommand = $derived(hasCreds || guestOnly || keepsCookie);
  const commands = $derived.by(() => {
    if (!issued) return null;
    const extra = [hasCreds ? credsEnv : "", clearApiToken ? "BGM_API_TOKEN=" : ""].filter(Boolean).join(" ");
    return {
      install: extra ? issued.install.replace(/ bash$/, ` ${extra} bash`) : issued.install,
      docker: hasCreds ? issued.docker.replace(/ (\S+)$/, ` ${credsDocker} $1`) : issued.docker,
      env: hasCreds ? `${issued.env}BGM_COOKIE=${cookieValue}\nBGM_USER_AGENT=${uaValue}\n` : issued.env,
    };
  });
  const rerun = $derived(`curl -fsSL ${me?.agg_url ?? ""}/install-probe.sh | sudo ${credsEnv} bash`);

  function resetCard() {
    cookie = "";
    guestOnly = false;
    rotation = null;
    changeCookie = false;
    clearApiToken = false;
  }
  function closeIssued() {
    issued = null;
    resetCard();
  }
  function openCreds(name: string) {
    credsFor = name;
    cookie = "";
    window.scrollTo({ top: 0, behavior: "smooth" });
  }
  function closeCreds() {
    credsFor = null;
    cookie = "";
  }

  const issuedProbe = $derived(issued ? probes.find((x) => x.name === issued!.probe) : undefined);
  // Whether the probe behind the token on screen has reported with it yet.
  // last_seen is not enough: a legacy shared secret keeps working for it.
  const onNewToken = $derived(!!issued && !!issuedProbe && issuedProbe.token_seen >= issued.issued_at);
  const oldStillReporting = $derived(
    !!issued && !!rotation?.legacy && !onNewToken && !!issuedProbe && issuedProbe.last_seen >= issued.issued_at,
  );
  const apiStillRefused = $derived(!!issuedProbe?.issues.some((i) => i.reason === "credential" && i.credential !== "cookie"));
  const issuedDone = $derived(
    onNewToken && (!!issuedProbe?.signed_in || guestOnly) && !(rotation?.apiRefused && apiStillRefused),
  );
  const credsProbe = $derived(credsFor ? probes.find((x) => x.name === credsFor) : undefined);
  // Poll while a card waits for a probe: the first report, or the first
  // signed-in one (up to 10 min).
  const waiting = $derived((!!issued && !issuedDone) || (!!credsProbe && !credsProbe.signed_in));
  $effect(() => {
    if (!waiting) return;
    const until = Date.now() + 10 * 60_000;
    const timer = setInterval(async () => {
      if (Date.now() > until) return clearInterval(timer);
      try {
        probes = await api<ConsoleProbe[]>("GET", "/api/console/probes");
      } catch {
        /* try again on the next tick */
      }
    }, 5000);
    return () => clearInterval(timer);
  });

  // Suggestions only: any ISO 3166-1 alpha-2 code is accepted.
  const COMMON_REGIONS = ["jp", "hk", "tw", "sg", "kr", "us", "ca", "de", "fr", "nl", "gb", "fi", "pl", "au", "in", "th", "vn", "my", "id", "ph", "ru", "br", "cn"];
  const regionNames = (() => {
    try {
      return new Intl.DisplayNames(["zh-CN"], { type: "region" });
    } catch {
      return null;
    }
  })();
  function regionName(code: string): string {
    if (!/^[a-z]{2}$/i.test(code)) return "";
    try {
      const name = regionNames?.of(code.toUpperCase()) ?? "";
      return name.toUpperCase() === code.toUpperCase() ? "" : name;
    } catch {
      return "";
    }
  }
  const CONTRIBUTING = "https://github.com/maho0x/bangumi-status/blob/main/CONTRIBUTING-PROBE.md";

  // --- Admin ------------------------------------------------------------------
  type Tab = "probes" | "operators" | "signatures" | "outbox";
  let tab = $state<Tab>("probes");
  let allProbes = $state<ConsoleProbe[]>([]);
  let operators = $state<OperatorEntry[]>([]);
  let signatures = $state<SignatureEntry[]>([]);
  let outbox = $state<OutboxEntry[]>([]);
  let sig = $state({ name: "", applies: "html", all: "" });

  async function loadAdmin() {
    try {
      [allProbes, operators, signatures, outbox] = await Promise.all([
        api<ConsoleProbe[]>("GET", "/api/console/admin/probes"),
        api<OperatorEntry[]>("GET", "/api/console/admin/operators"),
        api<SignatureEntry[]>("GET", "/api/console/admin/signatures"),
        api<OutboxEntry[]>("GET", "/api/console/admin/outbox"),
      ]);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }
  const updateProbe = (name: string, body: { standing?: string; operator?: string }) =>
    act(() => api("POST", `/api/console/admin/probes/${encodeURIComponent(name)}`, body));
  // Owners are named by Bangumi user id; slugs are only probe-name prefixes.
  const ownerOf = (slug?: string) => (slug ? operators.find((o) => o.slug === slug) : undefined);
  const assign = (name: string, current?: number) => {
    const id = prompt(
      `把 ${name} 交给谁？填对方的 Bangumi 数字 ID。对方还没登录过控制台的话，会在他第一次登录时自动归到他名下。留空表示收回。`,
      current ? String(current) : "",
    );
    if (id !== null) updateProbe(name, { operator: id.trim() });
  };
  const setOperator = (o: OperatorEntry, status: string) => {
    if (status === "disabled" && !confirm(`停用运营者 ${o.slug}？会结束其会话并停用其全部探针。`)) return;
    act(() => api("POST", `/api/console/admin/operators/${o.id}`, { status }));
  };
  const saveSignature = (ev: SubmitEvent) => {
    ev.preventDefault();
    act(async () => {
      const all = sig.all.split("\n").map((s) => s.trim()).filter(Boolean);
      await api("POST", "/api/console/admin/signatures", { name: sig.name.trim(), applies: sig.applies, all, builtin: false });
      sig = { name: "", applies: "html", all: "" };
    });
  };
  const deleteSignature = (name: string) => {
    if (confirm(`删除签名 ${name}？`)) act(() => api("DELETE", `/api/console/admin/signatures/${encodeURIComponent(name)}`));
  };

  const STANDING: Record<string, string> = { active: "参与判定", probation: "试用期", disabled: "已停用" };
  const REASON: Record<string, string> = { credential: "凭证失效" };
  const pct = (a?: number) => (a === undefined ? "—" : `${(a * 100).toFixed(1)}%`);
  const seen = (p: ConsoleProbe) => (!p.last_seen ? "尚未上报" : p.online ? "在线" : `离线 · ${fmtRelative(p.last_seen)}`);
  const when = (ts: number) => new Date(ts * 1000).toLocaleString("zh-CN", { hour12: false });
</script>

<section aria-label="探针控制台">
  <header class="hero">
    <div>
      <h1>探针控制台</h1>
      <p class="hero__intro">
        选个地区、填上你的 Bangumi 登录 Cookie、在服务器上运行一条命令，就能加入一个探针。新探针先试用：数据照常记录但不参与判定，24
        小时内与其他探针的一致率达到 95% 后自动转正。
      </p>
    </div>
    {#if me}
      <dl class="hero__meta">
        <div>
          <dt>运营者</dt>
          <dd class="num">{me.operator.slug}</dd>
        </div>
        <div>
          <dt>探针</dt>
          <dd class="num">{live} / {me.max_probes}</dd>
        </div>
        <div>
          <dt>&nbsp;</dt>
          <dd><button class="link-btn" type="button" onclick={logout}>退出登录</button></dd>
        </div>
      </dl>
    {/if}
  </header>

  {#if phase === "loading"}
    <div class="notice">加载中…</div>
  {:else if phase === "failed"}
    <div class="notice">控制台加载失败，请稍后刷新重试。</div>
  {:else if phase === "signed-out"}
    <div class="card login">
      <p>探针由社区成员在世界各地运行，用各自的 Bangumi 账号检测主站的登录状态。登录后，选个地区新建探针，填上登录 Cookie，把拼好的一条命令复制到你的服务器上运行即可；之后可以在这里查看探针状态，并绑定 Telegram 接收通知。</p>
      <a class="btn primary" href="/auth/bangumi/login">用 Bangumi 账号登录</a>
    </div>
  {:else if me}
    {#if error}
      <div class="notice error" role="alert">{error}</div>
    {/if}

    {#snippet credsForm()}
      <div class="creds">
        <label>
          <span>Cookie</span>
          <textarea bind:value={cookie} rows="2" placeholder="chii_auth=…; chii_sid=…" autocomplete="off" spellcheck="false"></textarea>
        </label>
        <p class="muted">
          在这个浏览器里登录 <a href="https://bangumi.tv/" target="_blank" rel="noopener">bangumi.tv</a>，按 F12 打开开发者工具 → Network（网络）→
          刷新页面 → 点第一个请求 → 在请求头（Request Headers）里复制 <code>Cookie</code> 的值，粘贴到上面。
        </p>
        {#if cookieLooksWrong}
          <p class="issue">这看起来不像 bangumi.tv 登录后的 Cookie（里面没有 <code>chii_auth</code>）。</p>
        {/if}
        <label>
          <span>User-Agent</span>
          <input bind:value={userAgent} autocomplete="off" spellcheck="false" />
        </label>
        <p class="muted">
          已自动填入这个浏览器的 UA。Cookie 必须从同一个浏览器复制，否则 Bangumi 可能拒绝这个登录状态。
        </p>
        <p class="muted">
          凭据只在这个页面里拼进命令，不会发送到我们的服务器；在你的服务器上也只用于请求 Bangumi，不会上报。
          {#if me && me.operator.share_oauth && me.oauth_stored}
            API 的登录检测用你的 Bangumi 授权，不用另外准备令牌。
          {:else if me && !me.operator.share_oauth}
            API 的登录检测：打开下方「把我的 Bangumi 授权交给我的探针」，就不用准备 <code>BGM_API_TOKEN</code>。
          {/if}
        </p>
      </div>
    {/snippet}

    {#if issued && commands}
      <div class="card reveal" role="status">
        <div class="reveal-head">
          <h2>
            {rotation ? "已重新签发" : "探针"} <code>{issued.probe}</code> <span class="region num">{issued.region.toUpperCase()}</span>
          </h2>
          <button class="link-btn" type="button" onclick={closeIssued}>我已保存，关闭</button>
        </div>
        <p class="warn">命令里带着这个探针的令牌，只显示这一次（服务器只保存哈希）。丢了可以重新签发。</p>
        <ol class="steps">
          <li>
            <strong>{rotation ? "登录凭据" : "填上登录凭据"}</strong>
            {#if keepsCookie}
              <p>
                这个探针已在检测登录状态。在它原来的服务器上重跑命令会保留 Cookie 和 UA，不用再填。
                <button class="link-btn" type="button" onclick={() => (changeCookie = true)}>换一个 Cookie</button>
              </p>
            {:else}
              <span class="muted">探针用它检测 bgm.tv 和 bangumi.tv 的登录状态，告警看的就是这两项</span>
              {@render credsForm()}
              {#if rotation?.signedIn}
                <button
                  class="link-btn"
                  type="button"
                  onclick={() => {
                    changeCookie = false;
                    cookie = "";
                  }}>不换了，保留原来的 Cookie</button
                >
              {:else if !hasCreds && !guestOnly}
                <button class="link-btn" type="button" onclick={() => (guestOnly = true)}>暂不填，先只检测公开页面</button>
              {/if}
            {/if}
            {#if rotation && oauthShared}
              <label class="check">
                <input type="checkbox" bind:checked={clearApiToken} />
                <span>
                  清除服务器上原来的 <code>BGM_API_TOKEN</code>，API 检测改用你的 Bangumi 授权
                  {#if rotation.apiRefused}<span class="issue">（它现在被 Bangumi 拒绝）</span>{/if}
                </span>
              </label>
            {:else if rotation?.apiRefused}
              <p class="issue">
                这个探针的 API 令牌被 Bangumi 拒绝。打开下方「把我的 Bangumi 授权交给我的探针」，或者在命令里换上新的
                <code>BGM_API_TOKEN</code>。
              </p>
            {/if}
          </li>
          <li>
            <strong>{rotation ? "在这个探针原来的服务器上以 root 运行" : "在服务器上以 root 运行"}</strong>
            <span class="muted">
              {rotation ? "令牌之外的设置都会保留；" : "Linux amd64 / arm64；"}已是 root 可去掉 sudo
            </span>
            {#if showCommand}
              {#if !hasCreds && !keepsCookie}
                <p class="issue">没有 Cookie 时探针只检测公开页面，不参与登录态的判定。之后可以在探针列表里点「加登录凭据」补上。</p>
              {/if}
              <div class="cmd">
                <pre>{commands.install}</pre>
                <button class="btn small" type="button" onclick={() => copy(commands.install)}>复制</button>
              </div>
              <details>
                <summary>{rotation ? "用 Docker 运行的" : "改用 Docker"}</summary>
                {#if rotation}
                  <p>
                    容器不会保留原来的设置：删掉旧容器后用这条命令重建。原来带了 Cookie、UA 等 <code>-e</code> 参数的话要照旧加上{keepsCookie
                      ? "，或者点上面的「换一个 Cookie」让页面拼进去"
                      : ""}。
                  </p>
                {/if}
                <div class="cmd">
                  <pre>{commands.docker}</pre>
                  <button class="btn small" type="button" onclick={() => copy(commands.docker)}>复制</button>
                </div>
                <p>容器不会自动更新。有新版本时控制台和机器人会提醒你，<code>docker pull</code> 后重建容器即可。</p>
              </details>
              <details>
                <summary>手动配置（compose、自己写环境变量文件）</summary>
                <div class="cmd">
                  <pre>{commands.env}</pre>
                  <button class="btn small" type="button" onclick={() => copy(commands.env)}>复制</button>
                </div>
              </details>
            {:else}
              <p class="muted">填好 Cookie 后，这里会出现拼好的命令。</p>
            {/if}
          </li>
          <li>
            <strong>{rotation ? "等它换上新令牌" : "等它上线"}</strong>
            <p class="live">
              {#if onNewToken && issuedProbe?.signed_in}
                <span class="status-dot status-ok"></span>
                {rotation ? "已换上新令牌" : "已上线"}，正在检测登录状态{issuedProbe.standing === "probation" ? " · 试用期中" : ""}。
              {:else if onNewToken}
                <span class="status-dot status-ok"></span> {rotation ? "已换上新令牌" : "已上线"}，但只检测公开页面
                {#if !guestOnly}（带 Cookie 的上报一般在一分钟内到达；一直这样的话，检查 Cookie 是否完整）{/if}
              {:else if oldStillReporting}
                <span class="status-dot"></span> 旧进程还在用共享密钥上报。在服务器上运行上面的命令后，这里会变成「已换上新令牌」。
              {:else}
                <span class="status-dot"></span> 等待{rotation ? "用新令牌的" : "首次"}上报…（运行命令后一分钟内）
              {/if}
            </p>
            {#if onNewToken && rotation?.apiRefused}
              <p class="live">
                {#if apiStillRefused}
                  <span class="status-dot"></span> API 检测的凭证失效标记会在下一次检测成功后解除…
                {:else}
                  <span class="status-dot status-ok"></span> API 检测的凭证已恢复。
                {/if}
              </p>
            {/if}
            {#if issuedDone}<p>这页可以关掉了。</p>{/if}
          </li>
        </ol>
      </div>
    {/if}

    {#if credsFor && !issued}
      <div class="card reveal" role="status">
        <div class="reveal-head">
          <h2>给 <code>{credsFor}</code> 加登录凭据</h2>
          <button class="link-btn" type="button" onclick={closeCreds}>关闭</button>
        </div>
        {@render credsForm()}
        {#if hasCreds}
          <p>在这个探针的服务器上以 root 运行，令牌和其他设置会保留：</p>
          <div class="cmd">
            <pre>{rerun}</pre>
            <button class="btn small" type="button" onclick={() => copy(rerun)}>复制</button>
          </div>
          <details>
            <summary>用 Docker 运行的</summary>
            <p>在原来的 <code>docker run</code> 命令里加上下面这段，删掉旧容器后重新运行：</p>
            <div class="cmd">
              <pre>{credsDocker}</pre>
              <button class="btn small" type="button" onclick={() => copy(credsDocker)}>复制</button>
            </div>
          </details>
          <p class="live">
            {#if credsProbe?.signed_in}
              <span class="status-dot status-ok"></span> 已开始检测登录状态。
            {:else}
              <span class="status-dot"></span> 等待带 Cookie 的上报…
            {/if}
          </p>
        {/if}
      </div>
    {/if}

    <div class="section-head">
      <h2>我的探针</h2>
      <span class="section-head__hint">探针 ID 为 {me.operator.slug}-名称</span>
    </div>
    {#if probes.length}
      <div class="table-wrap">
        <table>
          <thead>
            <tr><th>探针</th><th>状态</th><th>登录态</th><th>身份</th><th>版本</th><th>一致率</th><th></th></tr>
          </thead>
          <tbody>
            {#each probes as p (p.name)}
              <tr class:off={p.standing === "disabled"}>
                <td>
                  <code>{p.name}</code>
                  <span class="region num">{p.region.toUpperCase()}</span>
                  {#each p.issues as i}
                    <div class="issue">{REASON[i.reason] ?? i.reason} · {i.component}</div>
                  {/each}
                </td>
                <td>
                  <span class="status-dot" class:status-ok={p.online} class:status-down={!p.online && p.last_seen > 0}></span>
                  {seen(p)}
                </td>
                <td>
                  {#if !p.online}
                    <span class="muted">—</span>
                  {:else if p.signed_in}
                    <span class="badge active">检测中</span>
                  {:else}
                    <span class="badge guest" title="没有 Cookie：只检测公开页面">仅公开页面</span>
                  {/if}
                </td>
                <td><span class="badge {p.standing}">{STANDING[p.standing] ?? p.standing}</span></td>
                <td class="num">{p.version ?? "—"}{p.protocol === 1 ? " · v1" : ""}</td>
                <td class="num" title={`${p.agreement_checks} 次可比检测`}>{pct(p.agreement)}</td>
                <td class="actions">
                  {#if p.standing !== "disabled" && !(p.online && p.signed_in)}
                    <button class="link-btn" type="button" onclick={() => openCreds(p.name)}>加登录凭据</button>
                  {/if}
                  <button class="link-btn" type="button" disabled={busy} onclick={() => rotate(p)}>
                    {p.standing === "disabled" ? "重新启用" : "重新签发"}
                  </button>
                  {#if p.standing !== "disabled"}
                    <button class="link-btn danger" type="button" disabled={busy} onclick={() => retire(p.name)}>停用</button>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else}
      <p class="empty">还没有探针。在下面选个地区就能新建一个。</p>
    {/if}

    <form class="card create" onsubmit={create}>
      <label>
        <span>地区 <em class="region-name">{regionName(region.trim())}</em></span>
        <input class="region-input" list="regions" bind:value={region} required maxlength="2" placeholder="jp" autocomplete="off" />
        <datalist id="regions">
          {#each COMMON_REGIONS as c (c)}<option value={c}>{regionName(c)}</option>{/each}
        </datalist>
      </label>
      <label>
        <span>名称（可选）</span>
        <span class="prefixed">
          <span class="prefix num">{me.operator.slug}-</span>
          <input
            bind:value={suffix}
            maxlength="32"
            pattern="[a-z0-9]([a-z0-9\-]*[a-z0-9])?"
            placeholder={/^[a-z]{2}$/i.test(region.trim()) ? `${region.trim().toLowerCase()}-1` : "留空自动命名"}
            autocomplete="off"
          />
        </span>
      </label>
      <button class="btn primary" type="submit" disabled={busy || live >= me.max_probes}>新建探针</button>
      <p class="hint">
        地区是服务器所在国家的 ISO 3166-1 两位代码，中国大陆（cn）的探针只记录不投票。名称用小写字母、数字和 -，留空时自动取「地区-序号」。
      </p>
    </form>

    <div class="section-head"><h2>设置</h2></div>
    <div class="card settings">
      <div class="row">
        <div>
          <strong>Telegram 通知</strong>
          <p>探针离线、凭证失效、版本过旧、试用期结束时私信通知你。也可以直接在机器人里管理探针。</p>
        </div>
        {#if me.operator.telegram_linked}
          <button class="btn" type="button" disabled={busy} onclick={unlinkTelegram}>解除绑定</button>
        {:else if me.bot_username}
          <button class="btn" type="button" disabled={busy} onclick={linkTelegram}>绑定 Telegram</button>
        {:else}
          <span class="muted">机器人未运行</span>
        {/if}
      </div>
      {#if link && !me.operator.telegram_linked}
        <p class="link-code">
          打开 <a href={link.link} target="_blank" rel="noopener">{link.link}</a>，或把
          <code>/start {link.code}</code> 发给 @{me.bot_username}。绑定码 {Math.max(0, Math.round((link.expires_at - nowSec()) / 60))}
          分钟内有效，绑定后刷新本页。
        </p>
      {/if}
      <label class="row toggle">
        <div>
          <strong>暂停通知</strong>
          <p>维护服务器时可以先暂停，结束后记得恢复。</p>
        </div>
        <input type="checkbox" checked={me.operator.muted} disabled={busy} onchange={(e) => setting({ muted: e.currentTarget.checked })} />
      </label>
      <label class="row toggle">
        <div>
          <strong>把我的 Bangumi 授权交给我的探针</strong>
          <p>
            你的探针用你登录时的 Bangumi 授权做 API 登录检测，服务器自动续期，不必在服务器上放 <code>BGM_API_TOKEN</code>。授权只下发给你自己的探针。新运营者默认开启。
            {#if !me.oauth_stored}<br /><em>服务器上没有你的有效授权，请重新登录后再开启。</em>{/if}
          </p>
        </div>
        <input
          type="checkbox"
          checked={me.operator.share_oauth}
          disabled={busy || (!me.oauth_stored && !me.operator.share_oauth)}
          onchange={(e) => setting({ share_oauth: e.currentTarget.checked })}
        />
      </label>
    </div>

    {#if me.operator.admin}
      <div class="section-head">
        <h2>管理</h2>
        <nav class="tabs" aria-label="管理">
          {#each [["probes", "全部探针"], ["operators", "运营者"], ["signatures", "错误页签名"], ["outbox", "通知记录"]] as [id, label]}
            <button type="button" aria-pressed={tab === id} onclick={() => (tab = id as Tab)}>{label}</button>
          {/each}
        </nav>
      </div>

      {#if tab === "probes"}
        <div class="table-wrap">
          <table>
            <thead><tr><th>探针</th><th>运营者</th><th>状态</th><th>身份</th><th>一致率</th></tr></thead>
            <tbody>
              {#each allProbes as p (p.name)}
                {@const owner = ownerOf(p.operator)}
                <tr class:off={p.standing === "disabled"}>
                  <td>
                    <code>{p.name}</code> <span class="region num">{p.region.toUpperCase()}</span>
                    {#each p.issues as i}<div class="issue">{REASON[i.reason] ?? i.reason} · {i.component}</div>{/each}
                  </td>
                  <td>
                    <button class="link-btn" type="button" onclick={() => assign(p.name, owner?.bgm_user_id ?? p.pending_owner)}>
                      {#if owner}
                        {owner.nickname || owner.slug} · {owner.bgm_user_id}
                      {:else if p.pending_owner}
                        待 {p.pending_owner} 登录
                      {:else}
                        {p.operator ?? "（未认领）"}
                      {/if}
                    </button>
                  </td>
                  <td class="num">
                    {seen(p)}{p.protocol === 1 ? " · v1" : p.version ? ` · ${p.version}` : ""}
                    {#if p.online && !p.signed_in}<span class="badge guest">仅公开页面</span>{/if}
                  </td>
                  <td>
                    <select value={p.standing} disabled={busy} onchange={(e) => updateProbe(p.name, { standing: e.currentTarget.value })}>
                      <option value="active">参与判定</option>
                      <option value="probation">试用期</option>
                      <option value="disabled">已停用</option>
                    </select>
                  </td>
                  <td class="num" title={`${p.agreement_checks} 次可比检测`}>{pct(p.agreement)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else if tab === "operators"}
        <div class="table-wrap">
          <table>
            <thead><tr><th>运营者</th><th>Bangumi</th><th>探针</th><th>Telegram</th><th>加入</th><th></th></tr></thead>
            <tbody>
              {#each operators as o (o.id)}
                <tr class:off={o.status !== "active"}>
                  <td><code>{o.slug}</code> {o.nickname}</td>
                  <td><a href={`https://bgm.tv/user/${o.bgm_user_id}`} target="_blank" rel="noopener" class="num">{o.bgm_user_id}</a></td>
                  <td class="num">{o.probes}</td>
                  <td>{o.telegram_linked ? "已绑定" : "—"}</td>
                  <td class="num">{when(o.created_at).split(" ")[0]}</td>
                  <td class="actions">
                    {#if o.status === "active"}
                      <button class="link-btn danger" type="button" disabled={busy} onclick={() => setOperator(o, "disabled")}>停用</button>
                    {:else}
                      <button class="link-btn" type="button" disabled={busy} onclick={() => setOperator(o, "active")}>恢复</button>
                    {/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else if tab === "signatures"}
        <p class="hint">
          探针把响应正文转成小写后检查这些短语，全部出现即判为错误页。新签名在探针下一次拉取计划时生效（v2 探针），不需要重新部署。
        </p>
        <ul class="sigs">
          {#each signatures as s (s.name)}
            <li>
              <div>
                <code>{s.name}</code> <span class="badge">{s.applies}</span>
                {#if s.builtin}<span class="badge">内置</span>{/if}
                <div class="phrases">{s.all.map((a) => `“${a}”`).join(" + ")}</div>
              </div>
              {#if !s.builtin}
                <button class="link-btn danger" type="button" disabled={busy} onclick={() => deleteSignature(s.name)}>删除</button>
              {/if}
            </li>
          {/each}
        </ul>
        <form class="card create" onsubmit={saveSignature}>
          <label><span>名称</span><input bind:value={sig.name} required pattern="[a-z0-9_]{"{"}2,40{"}"}" placeholder="cf_502" /></label>
          <label>
            <span>适用于</span>
            <select bind:value={sig.applies}>
              <option value="html">HTML 页面</option>
              <option value="json">JSON 接口</option>
              <option value="all">全部</option>
            </select>
          </label>
          <label class="wide"><span>短语（每行一个，全部出现才匹配）</span><textarea bind:value={sig.all} rows="3" required></textarea></label>
          <button class="btn primary" type="submit" disabled={busy}>保存签名</button>
        </form>
      {:else}
        <ul class="outbox">
          {#each outbox as m (m.id)}
            <li class={m.state}>
              <div class="meta num">
                <span>{when(m.created_at)}</span><span>{m.channel}</span><span>{m.op}</span>
                <span class="badge">{m.state}</span>
                {#if m.attempts > 1}<span>×{m.attempts}</span>{/if}
                {#if m.error}<span class="err">{m.error}</span>{/if}
              </div>
              <pre>{m.text}</pre>
            </li>
          {/each}
        </ul>
      {/if}
    {/if}
  {/if}
</section>

<style>
  h1 { font-size: 30px; }
  .card {
    margin-bottom: 28px;
    padding: 18px;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--surface);
    box-shadow: var(--shadow-sm);
  }
  .card p { margin: 0; color: var(--text-dim); font-size: 13px; }
  .login { display: grid; gap: 16px; justify-items: start; }
  .notice.error { border-color: var(--down-line); background: var(--down-soft); color: var(--text); }

  .btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-height: 32px;
    padding: 4px 14px;
    border: 1px solid var(--border-strong);
    border-radius: 999px;
    background: var(--surface);
    color: var(--text);
    font-size: 13px;
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }
  .btn:hover { text-decoration: none; background: var(--surface-2); }
  .btn.primary { border-color: var(--brand); background: var(--brand); color: #fff; }
  .btn.primary:hover { background: var(--brand-ink); }
  .btn:disabled { opacity: 0.5; cursor: default; }
  .btn.small { min-height: 26px; padding: 2px 10px; font-size: 12px; }
  .link-btn {
    padding: 0;
    border: 0;
    background: none;
    color: var(--text-dim);
    font-size: 12.5px;
    cursor: pointer;
  }
  .link-btn:hover { color: var(--text); text-decoration: underline; }
  .link-btn.danger:hover { color: var(--down); }
  .link-btn:disabled { opacity: 0.5; cursor: default; }

  code, pre { font-family: var(--font-mono); font-size: 12.5px; }
  pre {
    margin: 6px 0;
    padding: 10px 12px;
    overflow-x: auto;
    border-radius: var(--radius-sm);
    background: var(--surface-2);
    white-space: pre-wrap;
    word-break: break-all;
  }

  .reveal { border-color: var(--degraded-line); }
  .reveal-head { display: flex; justify-content: space-between; align-items: baseline; gap: 12px; }
  .reveal h2 { font-size: 15px; }
  .warn { margin: 8px 0 12px !important; color: var(--text) !important; }
  .steps { display: grid; gap: 16px; margin: 0; padding-left: 20px; }
  .steps li > strong { margin-right: 8px; font-size: 13.5px; }
  .steps p { margin-top: 4px; }
  .steps code { font-size: 12px; }
  .cmd { display: flex; align-items: start; gap: 8px; }
  .cmd pre { flex: 1; min-width: 0; }
  .cmd .btn { margin-top: 6px; }
  details { margin-top: 6px; font-size: 12.5px; }
  summary { color: var(--text-dim); cursor: pointer; }
  .live { display: flex; align-items: center; gap: 6px; color: var(--text) !important; }
  .creds { display: grid; gap: 6px; margin: 8px 0; }
  .check { display: flex; align-items: flex-start; gap: 8px; margin-top: 8px; font-size: 13px; }
  .check input { margin-top: 3px; }
  .creds label { display: grid; gap: 4px; font-size: 12px; color: var(--text-faint); }
  .creds textarea, .creds input { width: 100%; font-family: var(--font-mono); font-size: 12px; }
  .badge.guest { border-color: var(--degraded-line); color: var(--text-dim); }

  .table-wrap { margin-bottom: 18px; overflow-x: auto; border: 1px solid var(--border); border-radius: var(--radius); background: var(--surface); }
  table { width: 100%; border-collapse: collapse; font-size: 13px; }
  th, td { padding: 10px 12px; border-bottom: 1px solid var(--border); text-align: left; vertical-align: top; }
  th { color: var(--text-faint); font-size: 11.5px; font-weight: 500; }
  tbody tr:last-child td { border-bottom: 0; }
  tr.off { opacity: 0.55; }
  td .status-dot { margin-right: 4px; }
  .region { margin-left: 6px; color: var(--text-faint); font-size: 11px; }
  .issue { margin-top: 4px; color: var(--down); font-size: 12px; }
  .actions { white-space: nowrap; text-align: right; }
  .actions .link-btn + .link-btn { margin-left: 12px; }
  .badge {
    display: inline-block;
    padding: 1px 8px;
    border: 1px solid var(--border);
    border-radius: 999px;
    color: var(--text-dim);
    font-size: 11.5px;
    white-space: nowrap;
  }
  .badge.active { border-color: var(--ok-line); background: var(--ok-soft); color: var(--text); }
  .badge.probation { border-color: var(--degraded-line); background: var(--degraded-soft); color: var(--text); }
  .empty { margin: 0 2px 18px; color: var(--text-faint); font-size: 13px; }

  .create { display: flex; flex-wrap: wrap; align-items: end; gap: 12px; }
  .create label { display: grid; gap: 4px; font-size: 12px; color: var(--text-faint); }
  .create label.wide { flex: 1 1 100%; }
  .create .hint { flex: 1 1 100%; }
  input, select, textarea {
    min-height: 32px;
    padding: 4px 10px;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--surface);
    color: var(--text);
    font: 13px var(--font-sans);
  }
  textarea { font-family: var(--font-mono); resize: vertical; }
  .prefixed { display: inline-flex; align-items: stretch; }
  .prefix {
    display: inline-flex;
    align-items: center;
    padding: 0 8px;
    border: 1px solid var(--border-strong);
    border-right: 0;
    border-radius: var(--radius-sm) 0 0 var(--radius-sm);
    background: var(--surface-2);
    color: var(--text-dim);
    font-size: 12.5px;
  }
  .prefixed input { border-radius: 0 var(--radius-sm) var(--radius-sm) 0; }
  .region-input { width: 88px; text-transform: lowercase; }
  .region-name { color: var(--text-dim); font-style: normal; }
  .hint { margin: 0 2px 14px; color: var(--text-faint); font-size: 12px; }

  .settings { display: grid; gap: 16px; }
  .settings .row { display: flex; justify-content: space-between; align-items: center; gap: 18px; }
  .settings strong { font-size: 13.5px; font-weight: 600; }
  .settings .row p { margin-top: 2px; font-size: 12.5px; }
  .toggle { cursor: pointer; }
  .toggle input { width: 18px; min-height: 18px; accent-color: var(--brand); }
  .link-code { padding: 10px 12px; border-radius: var(--radius-sm); background: var(--surface-2); color: var(--text) !important; }
  .link-code a { text-decoration: underline; }
  .muted { color: var(--text-faint); font-size: 12.5px; }

  .tabs { display: inline-flex; gap: 2px; padding: 2px; border: 1px solid var(--border); border-radius: 999px; background: var(--surface); }
  .tabs button {
    padding: 3px 10px;
    border: 0;
    border-radius: 999px;
    background: none;
    color: var(--text-faint);
    font-size: 12px;
    cursor: pointer;
  }
  .tabs button[aria-pressed="true"], .tabs button:hover { background: var(--surface-2); color: var(--text); }

  .sigs, .outbox { display: grid; gap: 8px; margin: 0 0 18px; padding: 0; list-style: none; }
  .sigs li {
    display: flex;
    justify-content: space-between;
    align-items: start;
    gap: 12px;
    padding: 10px 12px;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--surface);
  }
  .phrases { margin-top: 4px; color: var(--text-dim); font-size: 12.5px; }
  .outbox li { padding: 10px 12px; border: 1px solid var(--border); border-radius: var(--radius-sm); background: var(--surface); }
  .outbox li.failed, .outbox li.abandoned { border-color: var(--down-line); }
  .outbox .meta { display: flex; flex-wrap: wrap; gap: 10px; color: var(--text-faint); font-size: 11.5px; }
  .outbox .err { color: var(--down); }
  .outbox pre { margin-bottom: 0; font-size: 12px; }

  @media (max-width: 640px) {
    .settings .row { align-items: start; }
    .actions { text-align: left; }
  }
</style>
