// chaos 探针：故障注入期间持续打 send + sync，输出错误率与延迟分布。
//
// 由 run_slo.py chaos 子命令调用（TOKEN / ROOM_ID 已预创建）：
//   TOKEN=... ROOM_ID=... DURATION=5s RESULT_FILE=/tmp/chaos-baseline.json \
//   k6 run scripts/load-test/slo_probe.js

import http from 'k6/http';
import { check, sleep } from 'k6';
import { Counter, Rate, Trend } from 'k6/metrics';
import { BASE_URL, authHeaders, sendMessage, writeSummary } from './lib.js';

const TOKEN = __ENV.TOKEN || '';
const ROOM_ID = __ENV.ROOM_ID || '';
const PROBE_TIMEOUT_MS = Number(__ENV.PROBE_TIMEOUT_MS || 3000);
const SLEEP_MS = Number(__ENV.SLEEP_MS || 100);

if (!TOKEN || !ROOM_ID) {
  throw new Error('TOKEN and ROOM_ID must be provided');
}

const probeSendDuration = new Trend('slo_probe_send_duration', true);
const probeSyncDuration = new Trend('slo_probe_sync_duration', true);
const probeSendOk = new Rate('slo_probe_send_ok');
const probeSyncOk = new Rate('slo_probe_sync_ok');
const probes = new Counter('slo_probe_total');

export const options = {
  summaryTrendStats: ['avg', 'min', 'med', 'max', 'p(90)', 'p(95)', 'p(99)'],
  scenarios: {
    probe: {
      executor: 'constant-vus',
      vus: Number(__ENV.VUS || 2),
      duration: __ENV.DURATION || '5s',
      gracefulStop: '5s',
    },
  },
  thresholds: {
    // 故障注入阶段允许失败；阈值仅作为默认健康检查提示，run_slo.py 以 JSON 结果为准。
    slo_probe_send_ok: ['rate>=0'],
    slo_probe_sync_ok: ['rate>=0'],
  },
};

function requestParams(token) {
  return {
    headers: authHeaders(token),
    timeout: `${Math.max(1, PROBE_TIMEOUT_MS / 1000)}s`,
  };
}

export default function () {
  probes.add(1);
  const sendRes = http.put(
    `${BASE_URL}/_matrix/client/v3/rooms/${encodeURIComponent(ROOM_ID)}/send/m.room.message/${Date.now()}_${__VU}_${__ITER}`,
    JSON.stringify({ msgtype: 'm.text', body: `chaos probe vu=${__VU} iter=${__ITER}` }),
    Object.assign(requestParams(TOKEN), { headers: { Authorization: `Bearer ${TOKEN}`, 'Content-Type': 'application/json' } }),
  );
  const sendOk = check(sendRes, { 'probe send 200': (r) => r.status === 200 });
  probeSendOk.add(sendOk);
  probeSendDuration.add(sendRes.timings.duration);

  const syncRes = http.get(
    `${BASE_URL}/_matrix/client/v3/sync?timeout=0`,
    Object.assign(requestParams(TOKEN), { tags: { op: 'chaos_sync' } }),
  );
  const syncOk = check(syncRes, { 'probe sync 200': (r) => r.status === 200 });
  probeSyncOk.add(syncOk);
  probeSyncDuration.add(syncRes.timings.duration);

  sleep(SLEEP_MS / 1000);
}

export function handleSummary(data) {
  const m = data.metrics;
  return writeSummary(data, {
    scenario: 'chaos_probe',
    phase: __ENV.PHASE || 'unknown',
    probe_total: m.slo_probe_total ? m.slo_probe_total.values.count : 0,
    send_ok_rate: m.slo_probe_send_ok ? Number(m.slo_probe_send_ok.values.rate.toFixed(6)) : 0,
    sync_ok_rate: m.slo_probe_sync_ok ? Number(m.slo_probe_sync_ok.values.rate.toFixed(6)) : 0,
    send_p95_ms: m.slo_probe_send_duration ? Math.round(m.slo_probe_send_duration.values['p(95)'] || 0) : 0,
    sync_p95_ms: m.slo_probe_sync_duration ? Math.round(m.slo_probe_sync_duration.values['p(95)'] || 0) : 0,
    send_p99_ms: m.slo_probe_send_duration ? Math.round(m.slo_probe_send_duration.values['p(99)'] || 0) : 0,
    sync_p99_ms: m.slo_probe_sync_duration ? Math.round(m.slo_probe_sync_duration.values['p(99)'] || 0) : 0,
  });
}
