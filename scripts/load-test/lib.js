// SLO / chaos 压测脚本公共 k6 工具（2027-01 生产级压测框架）
// 约定：所有脚本通过 BASE_URL 指向被测栈；默认值是本地 dev 实例 http://127.0.0.1:8008。

import http from 'k6/http';
import { check } from 'k6';

export const BASE_URL = __ENV.BASE_URL || 'http://127.0.0.1:8008';

export function authHeaders(token, extra) {
  const headers = { Authorization: `Bearer ${token}` };
  if (extra) {
    Object.assign(headers, extra);
  }
  return headers;
}

export function jsonHeaders(token) {
  return authHeaders(token, { 'Content-Type': 'application/json' });
}

let seq = 0;

// 注意：__VU/__ITER 在 k6 的 init/setup 上下文不可用，这里用模块级自增序号 +
// 时间戳 + 随机串保证唯一性。
export function uniqueSuffix(prefix) {
  seq += 1;
  return `${prefix}_${seq}_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`;
}

export function registerUser(prefix) {
  const suffix = uniqueSuffix(prefix);
  const username = suffix.slice(0, 40);
  const res = http.post(
    `${BASE_URL}/_matrix/client/v3/register`,
    JSON.stringify({
      username,
      password: 'SloProbe123!',
      auth: { type: 'm.login.dummy' },
      device_id: `SLO_${suffix}`.slice(0, 40),
    }),
    { headers: { 'Content-Type': 'application/json' }, tags: { op: 'register' } },
  );
  const ok = check(res, { 'register 200': (r) => r.status === 200 });
  if (!ok) {
    throw new Error(`register failed status=${res.status} body=${res.body}`);
  }
  const body = res.json();
  return { token: body.access_token, user_id: body.user_id, device_id: body.device_id };
}

export function createRoom(token, body) {
  const res = http.post(
    `${BASE_URL}/_matrix/client/v3/createRoom`,
    JSON.stringify(body || { name: 'slo-load-room' }),
    { headers: jsonHeaders(token), tags: { op: 'create_room' } },
  );
  const ok = check(res, { 'createRoom 200': (r) => r.status === 200 });
  if (!ok) {
    throw new Error(`createRoom failed status=${res.status} body=${res.body}`);
  }
  return res.json('room_id');
}

export function inviteUser(token, roomId, userId) {
  const res = http.post(
    `${BASE_URL}/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/invite`,
    JSON.stringify({ user_id: userId }),
    { headers: jsonHeaders(token), tags: { op: 'invite' } },
  );
  if (res.status !== 200) {
    throw new Error(`invite failed status=${res.status} body=${res.body}`);
  }
}

export function joinRoom(token, roomId) {
  const res = http.post(
    `${BASE_URL}/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/join`,
    JSON.stringify({}),
    { headers: jsonHeaders(token), tags: { op: 'join' } },
  );
  if (res.status !== 200) {
    throw new Error(`join failed status=${res.status} body=${res.body}`);
  }
}

export function initialSync(token) {
  const res = http.get(`${BASE_URL}/_matrix/client/v3/sync?timeout=0`, {
    headers: authHeaders(token),
    tags: { op: 'initial_sync' },
  });
  if (res.status !== 200) {
    throw new Error(`initial sync failed status=${res.status} body=${res.body}`);
  }
  return res.json('next_batch');
}

export function sendMessage(token, roomId, body, txnPrefix) {
  const txn = uniqueSuffix(txnPrefix || 'slo');
  return http.put(
    `${BASE_URL}/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/send/m.room.message/${txn}`,
    JSON.stringify({ msgtype: 'm.text', body }),
    { headers: jsonHeaders(token), tags: { op: 'send' } },
  );
}

export function writeSummary(data, defaults) {
  const path = __ENV.RESULT_FILE || 'slo-summary.json';
  const m = data.metrics || {};
  const payload = Object.assign(
    {
      timestamp: new Date().toISOString(),
      base_url: BASE_URL,
      total_requests: m.http_reqs ? m.http_reqs.values.count : 0,
      http_req_failed_rate: m.http_req_failed ? Number(m.http_req_failed.values.rate.toFixed(6)) : 0,
      http_req_duration_p95_ms: m.http_req_duration ? Math.round(m.http_req_duration.values['p(95)'] || 0) : 0,
      http_req_duration_p99_ms: m.http_req_duration ? Math.round(m.http_req_duration.values['p(99)'] || 0) : 0,
    },
    defaults || {},
  );
  const out = {};
  out[path] = JSON.stringify(payload, null, 2);
  console.log(`[summary] ${JSON.stringify(payload)}`);
  return out;
}
