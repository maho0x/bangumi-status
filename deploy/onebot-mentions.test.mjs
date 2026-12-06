import test from 'node:test';
import assert from 'node:assert/strict';
import { alertStep, commitAlert, initialAlertState, formatDuration } from './onebot-mentions.mjs';

const T0 = 1796501937; // 2026-12-06 04:18:57 CST
const snap = (now, statuses, authCheck = now - 10) => ({ updated_at: now - 5, components: [
  { domain: 'bgm.tv', kind: 'guest', status: 'ok', last_check: now - 10 },
  { domain: 'bgm.tv', kind: 'auth', status: statuses.bgm, since: T0, last_check: authCheck },
  { domain: 'bangumi.tv', kind: 'auth', status: statuses.bangumi, since: T0 + 30, last_check: authCheck },
  { domain: 'api.bgm.tv', kind: 'auth', status: 'down', since: T0, last_check: now - 10 },
]});

test('outage opens after two down polls, merges, recovers after two ok polls', () => {
  let s = initialAlertState(), r;
  r = alertStep(s, snap(T0 + 60, { bgm: 'down', bangumi: 'ok' }), T0 + 60);
  assert.equal(r.message, null); s = r.state;
  r = alertStep(s, snap(T0 + 90, { bgm: 'down', bangumi: 'ok' }), T0 + 90);
  assert.match(r.message, /^Bangumi 可能Boom了\n🔴 bgm\.tv（登录） 中断\n开始于 12\/06 04:18\n/);
  assert.doesNotMatch(r.message, /api\.bgm\.tv/);
  s = commitAlert(r.pending);
  assert.deepEqual(s.open, { since: T0, domains: ['bgm.tv'] });
  r = alertStep(s, snap(T0 + 120, { bgm: 'down', bangumi: 'down' }), T0 + 120);
  assert.equal(r.message, null); s = r.state;
  assert.deepEqual(s.open.domains, ['bgm.tv', 'bangumi.tv']);
  r = alertStep(s, snap(T0 + 1500, { bgm: 'ok', bangumi: 'ok' }), T0 + 1500);
  assert.equal(r.message, null); s = r.state;
  r = alertStep(s, snap(T0 + 1530, { bgm: 'ok', bangumi: 'ok' }), T0 + 1530);
  assert.match(r.message, /^Bangumi 活了！\nbgm\.tv、bangumi\.tv 恢复正常，这次大概炸了 26 分钟。\n恢复于 12\/06 04:44\n#活了$/);
  s = commitAlert(r.pending);
  assert.equal(s.open, null);
});

test('single-poll blip and stale data send nothing; failed send retries', () => {
  let s = initialAlertState(), r;
  r = alertStep(s, snap(T0, { bgm: 'down', bangumi: 'ok' }), T0); s = r.state;
  r = alertStep(s, snap(T0 + 30, { bgm: 'ok', bangumi: 'ok' }), T0 + 30); s = r.state;
  r = alertStep(s, snap(T0 + 60, { bgm: 'down', bangumi: 'ok' }), T0 + 60);
  assert.equal(r.message, null); s = r.state;
  r = alertStep(s, snap(T0 + 90, { bgm: 'down', bangumi: 'ok' }), T0 + 600);
  assert.equal(r.message, null, 'stale snapshot ignored'); s = r.state;
  r = alertStep(s, snap(T0 + 90, { bgm: 'down', bangumi: 'ok' }), T0 + 90);
  assert.equal(r.message, null, 'stale snapshot broke the confirmation streak');
  r = alertStep(r.state, snap(T0 + 120, { bgm: 'down', bangumi: 'ok' }), T0 + 120);
  assert.ok(r.message); // send fails, so do not commit
  r = alertStep(r.state, snap(T0 + 150, { bgm: 'down', bangumi: 'ok' }), T0 + 150);
  assert.ok(r.message, 'retried on next poll');
});

test('durations', () => {
  assert.equal(formatDuration(20), '1 分钟');
  assert.equal(formatDuration(3600), '1 小时');
  assert.equal(formatDuration(5400), '1 小时 30 分钟');
});

test('stale or degraded components never count as recovered (12-06 false recovery)', () => {
  let s = { ...initialAlertState(), open: { since: T0, domains: ['bgm.tv', 'bangumi.tv'] } }, r;
  const silentSince = T0 + 1620; // probes stopped reporting auth results
  for (let t = T0 + 2000; t < T0 + 4000; t += 30) {
    r = alertStep(s, snap(t, { bgm: 'ok', bangumi: 'ok' }, silentSince), t);
    assert.equal(r.message, null, `stale ok at ${t} must not recover`); s = r.state;
  }
  for (let t = T0 + 4000; t < T0 + 4300; t += 30) {
    r = alertStep(s, snap(t, { bgm: 'degraded', bangumi: 'ok' }), t);
    assert.equal(r.message, null, 'degraded must not recover'); s = r.state;
  }
  r = alertStep(s, snap(T0 + 4300, { bgm: 'ok', bangumi: 'ok' }), T0 + 4300); s = r.state;
  r = alertStep(s, snap(T0 + 4330, { bgm: 'ok', bangumi: 'ok' }), T0 + 4330);
  assert.match(r.message, /^Bangumi 活了！/);
});

test('stale down data does not open an outage', () => {
  let s = initialAlertState(), r;
  for (let t = T0; t < T0 + 300; t += 30) {
    r = alertStep(s, snap(t, { bgm: 'down', bangumi: 'down' }, T0 - 1000), t);
    assert.equal(r.message, null); s = r.state;
  }
});

test('missing auth, a guest outage, and old successful checks cannot close a tracked outage', () => {
  const state = { ...initialAlertState(), open: { since: T0, domains: ['bgm.tv', 'bangumi.tv'] } };
  const now = T0 + 120;
  const bothOK = snap(now, { bgm: 'ok', bangumi: 'ok' });
  bothOK.components[0].status = 'down';
  let r = alertStep(state, bothOK, now);
  assert.equal(r.message, null);
  r = alertStep(r.state, bothOK, now + 30);
  assert.equal(r.message, null, 'the same successful samples count only once');
  const missing = snap(now + 60, { bgm: 'ok', bangumi: 'ok' });
  missing.components = missing.components.filter(c => c.domain !== 'bangumi.tv');
  r = alertStep(r.state, missing, now + 60);
  assert.equal(r.message, null);
  r = alertStep(r.state, snap(now + 90, { bgm: 'ok', bangumi: 'ok' }), now + 90);
  assert.equal(r.message, null, 'the missing auth check resets the streak');
  r = alertStep(r.state, snap(now + 120, { bgm: 'ok', bangumi: 'ok' }), now + 120);
  assert.match(r.message, /^Bangumi 活了！/);
});

test('guest failure and alternating authenticated failures never open an incident', () => {
  const steps = [
    { bgm: 'ok', bangumi: 'ok' },
    { bgm: 'down', bangumi: 'ok' },
    { bgm: 'ok', bangumi: 'down' },
    { bgm: 'down', bangumi: 'none' },
  ];
  let state = initialAlertState();
  for (const [i, statuses] of steps.entries()) {
    const now = T0 + 30 * i;
    const current = snap(now, statuses);
    current.components[0].status = 'down';
    const r = alertStep(state, current, now);
    assert.equal(r.message, null);
    state = r.state;
  }
});
