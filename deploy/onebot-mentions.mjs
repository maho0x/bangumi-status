// Respond to mentions in one QQ group using SnowLuma's local OneBot APIs,
// and push bgm.tv / bangumi.tv outage and recovery alerts to the same group.
// Runs alongside SnowLuma, with its account configuration mounted read-only.
import { readFile, writeFile, rename } from 'node:fs/promises';
import { pathToFileURL } from 'node:url';

const groupID = Number(process.env.ONEBOT_GROUP_ID);
const configFile = process.env.ONEBOT_CONFIG || '/app/data/config/onebot.json';
const statusURL = process.env.STATUS_URL || 'https://bgm-status.ry.mk/api/status';
const alertStateFile = process.env.ALERT_STATE || '';
const alertPollMs = 30000;
const reconnectMs = 5000;

// Same scope as the aggregator's own QQ/Telegram alerts: the two main domains.
export const ALERT_DOMAINS = ['bgm.tv', 'bangumi.tv'];
const STALE_SECONDS = 120;
// Match the aggregator's window for a live probe result.
const COMPONENT_FRESH_SECONDS = 180;
const pageURL = 'https://bgm-status.ry.mk';

export function mentioned(event, targetGroup) {
  if (event.post_type !== 'message' || event.message_type !== 'group' ||
      event.group_id !== targetGroup || !event.self_id || event.user_id === event.self_id ||
      !Number.isInteger(event.message_id) || !Array.isArray(event.message)) return false;
  return event.message.some(part => part?.type === 'at' && String(part.data?.qq) === String(event.self_id));
}

function beijing(seconds, withSeconds = true) {
  return new Intl.DateTimeFormat('zh-CN', {
    timeZone: 'Asia/Shanghai', hour12: false, month: '2-digit', day: '2-digit',
    hour: '2-digit', minute: '2-digit', ...(withSeconds ? { second: '2-digit' } : {}),
  }).format(new Date(seconds * 1000));
}

export function formatStatus(snapshot, now = Date.now()) {
  if (!Array.isArray(snapshot.components) || !snapshot.components.length ||
      !Number.isFinite(snapshot.updated_at) || now / 1000 - snapshot.updated_at > 120) {
    return 'Bangumi 状态暂时无法获取，请稍后再试。\nhttps://bgm-status.ry.mk';
  }
  const names = { none: '⚪ 无近期有效数据', ok: '🟢 正常', degraded: '🟡 异常', down: '🔴 中断' };
  const components = snapshot.components.filter(c => c.kind === 'auth');
  if (!components.length) return 'Bangumi 登录状态暂时无法获取，请稍后再试。\nhttps://bgm-status.ry.mk';
  const rows = components.map(c => {
    const status = fresh(c, now / 1000) ? c.status : 'none';
    return `${c.domain}（登录）：${names[status] || '⚪ 未知'}`;
  });
  return `Bangumi 站点状态（北京时间 ${beijing(snapshot.updated_at)}）\n${rows.join('\n')}\nhttps://bgm-status.ry.mk`;
}

function componentName(c) {
  return `${c.domain}（${c.kind === 'auth' ? '登录' : '游客'}）`;
}

export function formatDuration(seconds) {
  const minutes = Math.max(1, Math.round(seconds / 60));
  if (minutes < 60) return `${minutes} 分钟`;
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  return rest ? `${hours} 小时 ${rest} 分钟` : `${hours} 小时`;
}

export function outageMessage(components, since) {
  const rows = components.map(c => `🔴 ${componentName(c)} 中断`);
  return `Bangumi 可能Boom了\n${rows.join('\n')}\n开始于 ${beijing(since, false)}\n${pageURL}\n#炸`;
}

export function recoveryMessage(domains, since, now) {
  return `Bangumi 活了！\n${domains.join('、')} 恢复正常，这次大概炸了 ${formatDuration(now - since)}。\n` +
    `恢复于 ${beijing(now, false)}\n#活了`;
}

function fresh(c, nowSeconds) {
  return Number.isFinite(c.last_check) && c.last_check > 0 && nowSeconds - c.last_check <= COMPONENT_FRESH_SECONDS && c.last_check <= nowSeconds + COMPONENT_FRESH_SECONDS;
}

function latestHealthyCheck(c) {
  if (!Array.isArray(c.probe_views)) return c.last_check;
  return Math.max(0, ...c.probe_views.filter(v => v.status === 'ok' && v.region !== 'cn').map(v => v.ts));
}

export function initialAlertState() {
  return { open: null, pendingDown: [], recoveryChecks: null };
}

// One poll. Returns the next state and the message to send, if any. The state
// only records an outage as open (or closed) once the message is confirmed
// sent, via commitAlert, so a failed send is retried on the next poll.
export function alertStep(state, snapshot, nowSeconds) {
  const next = { ...state, pendingDown: [], recoveryChecks: null };
  if (!Array.isArray(snapshot?.components) || !Number.isFinite(snapshot.updated_at) ||
      Math.abs(nowSeconds - snapshot.updated_at) > STALE_SECONDS) {
    return { state: next, message: null };
  }
  const watched = new Map(snapshot.components
    .filter(c => c.kind === 'auth' && ALERT_DOMAINS.includes(c.domain))
    .map(c => [c.domain, c]));
  const down = [...watched.values()].filter(c => c.status === 'down' && fresh(c, nowSeconds));
  if (!state.open) {
    next.pendingDown = down.map(c => c.domain);
    const confirmed = down.filter(c => state.pendingDown.includes(c.domain));
    if (!confirmed.length) return { state: next, message: null };
    const sinces = confirmed.map(c => c.since).filter(t => Number.isFinite(t) && t > 0 && t <= nowSeconds);
    const since = sinces.length ? Math.min(...sinces) : nowSeconds;
    return {
      state: next,
      message: outageMessage(confirmed, since),
      pending: { open: { since, domains: confirmed.map(c => c.domain) } },
    };
  }
  const domains = [...new Set([...state.open.domains, ...down.map(c => c.domain)])];
  next.open = { ...state.open, domains };
  const affected = domains.map(domain => watched.get(domain));
  if (!affected.length || !affected.every(c => c?.status === 'ok' && fresh(c, nowSeconds))) {
    return { state: next, message: null };
  }
  next.recoveryChecks = state.recoveryChecks || Object.fromEntries(affected.map(c => [c.domain, latestHealthyCheck(c)]));
  // The second poll must see a newer result for each affected auth endpoint.
  if (!affected.every(c => latestHealthyCheck(c) > (next.recoveryChecks[c.domain] ?? Infinity))) {
    return { state: next, message: null };
  }
  return {
    state: next,
    message: recoveryMessage(ALERT_DOMAINS.filter(d => domains.includes(d)), state.open.since, nowSeconds),
    pending: { open: null },
  };
}

export function commitAlert(pending) {
  return { ...initialAlertState(), open: pending.open };
}

async function loadAlertState() {
  if (!alertStateFile) return initialAlertState();
  try {
    const saved = JSON.parse(await readFile(alertStateFile, 'utf8'));
    return { ...initialAlertState(), open: saved.open ?? null };
  } catch (err) {
    if (err.code !== 'ENOENT') console.warn('alert state unreadable, starting fresh:', err.message);
    return initialAlertState();
  }
}

async function saveAlertState(state) {
  if (!alertStateFile) return;
  const tmp = `${alertStateFile}.tmp`;
  await writeFile(tmp, JSON.stringify({ open: state.open }));
  await rename(tmp, alertStateFile);
}

async function accessToken() {
  const cfg = JSON.parse(await readFile(configFile, 'utf8'));
  const http = cfg.networks?.httpServers?.find(x => x.port === 3000 && x.accessToken);
  if (!http) throw new Error('OneBot HTTP configuration missing');
  return http.accessToken;
}

async function action(token, actionName, body) {
  const response = await fetch(`http://127.0.0.1:3000/${actionName}`, {
    method: 'POST', headers: { 'content-type': 'application/json', authorization: `Bearer ${token}` },
    body: JSON.stringify(body), signal: AbortSignal.timeout(10000),
  });
  if (!response.ok) throw new Error(`OneBot HTTP ${response.status}`);
  const data = await response.json();
  if (data.status !== 'ok' || data.retcode !== 0) throw new Error(`OneBot retcode ${data.retcode}`);
}

async function fetchStatus() {
  const response = await fetch(statusURL, { signal: AbortSignal.timeout(10000), cache: 'no-store' });
  if (!response.ok) throw new Error(`status HTTP ${response.status}`);
  return response.json();
}

async function watchAlerts() {
  let state = await loadAlertState();
  let savedOpen = JSON.stringify(state.open);
  console.log(`outage alerts enabled for ${ALERT_DOMAINS.join(', ')}` +
    (state.open ? ` (outage open since ${state.open.since})` : ''));
  for (;;) {
    let snapshot;
    try {
      snapshot = await fetchStatus();
    } catch (err) {
      console.warn('outage status lookup failed:', err.message);
    }
    try {
      const step = alertStep(state, snapshot, Math.floor(Date.now() / 1000));
      state = step.state;
      if (step.message) {
        await action(await accessToken(), 'send_group_msg', { group_id: groupID, message: [
          { type: 'text', data: { text: step.message } },
        ] });
        state = commitAlert(step.pending);
        console.log(step.pending.open ? 'outage alert sent' : 'recovery alert sent');
      }
    } catch (err) {
      console.warn('outage alert poll failed:', err.message);
    }
    const open = JSON.stringify(state.open);
    if (open !== savedOpen) {
      try {
        await saveAlertState(state);
        savedOpen = open;
      } catch (err) {
        console.warn('saving outage state failed:', err.message);
      }
    }
    await new Promise(resolve => setTimeout(resolve, alertPollMs));
  }
}

async function reply(event, token) {
  let text;
  try {
    text = formatStatus(await fetchStatus());
  } catch (err) {
    console.warn('status lookup failed:', err.message);
    text = 'Bangumi 状态暂时无法获取，请稍后再试。\nhttps://bgm-status.ry.mk';
  }
  await action(token, 'send_group_msg', { group_id: groupID, message: [
    { type: 'reply', data: { id: String(event.message_id) } },
    { type: 'text', data: { text } },
  ] });
  console.log('status reply sent');
}

async function connect() {
  const cfg = JSON.parse(await readFile(configFile, 'utf8'));
  const http = cfg.networks?.httpServers?.find(x => x.port === 3000 && x.accessToken);
  const ws = cfg.networks?.wsServers?.find(x => x.port === 3001 && x.accessToken);
  if (!http || !ws) throw new Error('OneBot HTTP or WebSocket configuration missing');
  // URL is never logged: the query string holds the OneBot token.
  const socket = new WebSocket(`ws://127.0.0.1:3001/?access_token=${encodeURIComponent(ws.accessToken)}`);
  const seen = new Map();
  socket.onopen = () => console.log('OneBot event stream connected');
  socket.onmessage = ({ data }) => {
    try {
      const event = JSON.parse(data);
      if (!mentioned(event, groupID)) return;
      const now = Date.now();
      for (const [id, time] of seen) if (now - time > 300000) seen.delete(id);
      if (seen.has(event.message_id)) return;
      seen.set(event.message_id, now);
      reply(event, http.accessToken).catch(err => console.warn('status reply failed:', err.message));
    } catch { console.warn('invalid OneBot event'); }
  };
  socket.onerror = () => console.warn('OneBot event stream error');
  await new Promise(resolve => { socket.onclose = resolve; });
}

async function main() {
  if (!Number.isSafeInteger(groupID) || groupID <= 0) throw new Error('ONEBOT_GROUP_ID must be a positive group number');
  if (alertStateFile) watchAlerts().catch(err => console.error('outage alerts stopped:', err.message));
  for (;;) {
    try { await connect(); } catch (err) { console.warn('OneBot connection failed:', err.message); }
    await new Promise(resolve => setTimeout(resolve, reconnectMs));
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch(err => { console.error(err.message); process.exitCode = 1; });
}
