// SLO 场景 3：联邦出站队列积压（blackhole 远端 + 本地发送延迟）
//
// 远端成员与房间由 run_slo.py 预先创建并注入：
//   TOKEN=<本地用户 token> ROOM_ID=<带 @remote:blackhole.example 成员的真实房间> \
//   FED_MESSAGES=20 RESULT_FILE=/tmp/federation-backlog.json \
//   BASE_URL=http://127.0.0.1:8008 k6 run scripts/load-test/slo_federation_backlog.js
//
// 目标：远端不可达（队列 FIFO 头部阻塞/stuck）时，本地 send / sync 不受拖累；
// 队列积压深度由 run_slo.py 通过 psql 查询 federation_queue 记录在 summary 中。

import http from 'k6/http';
import { check, sleep } from 'k6';
import { Counter, Rate, Trend } from 'k6/metrics';
import { BASE_URL, authHeaders, sendMessage, writeSummary } from './lib.js';

const TOKEN = __ENV.TOKEN || '';
const ROOM_ID = __ENV.ROOM_ID || '';
const FED_MESSAGES = Number(__ENV.FED_MESSAGES || 20);
const SEND_INTERVAL_MS = Number(__ENV.SEND_INTERVAL_MS || 100);

if (!TOKEN || !ROOM_ID) {
  throw new Error('TOKEN and ROOM_ID must be provided by run_slo.py');
}

const sendDuration = new Trend('slo_send_duration', true);
const syncDuration = new Trend('slo_sync_duration', true);
const sendOk = new Rate('slo_send_ok');
const messagesSent = new Counter('slo_messages_sent');

export const options = {
  summaryTrendStats: ['avg', 'min', 'med', 'max', 'p(90)', 'p(95)', 'p(99)'],
  scenarios: {
    federation_backlog: {
      executor: 'per-vu-iterations',
      vus: 1,
      iterations: 1,
      maxDuration: '2m',
      gracefulStop: '5s',
    },
  },
  thresholds: {
    http_req_failed: ['rate<0.01'],
    slo_send_ok: ['rate>0.99'],
  },
};

export default function () {
  for (let i = 0; i < FED_MESSAGES; i += 1) {
    const res = sendMessage(TOKEN, ROOM_ID, `federation backlog probe ${i}`);
    const ok = check(res, { 'send 200': (r) => r.status === 200 });
    sendOk.add(ok);
    sendDuration.add(res.timings.duration);
    if (ok) {
      messagesSent.add(1);
    }
    sleep(SEND_INTERVAL_MS / 1000);
  }

  const syncRes = http.get(`${BASE_URL}/_matrix/client/v3/sync?timeout=0`, {
    headers: authHeaders(TOKEN),
    tags: { op: 'sync' },
  });
  check(syncRes, { 'sync 200': (r) => r.status === 200 });
  syncDuration.add(syncRes.timings.duration);
}

export function handleSummary(data) {
  const m = data.metrics;
  return writeSummary(data, {
    scenario: 'federation_backlog',
    fed_messages: FED_MESSAGES,
    send_p95_ms: m.slo_send_duration ? Math.round(m.slo_send_duration.values['p(95)'] || 0) : 0,
    send_p99_ms: m.slo_send_duration ? Math.round(m.slo_send_duration.values['p(99)'] || 0) : 0,
    send_ok_rate: m.slo_send_ok ? Number(m.slo_send_ok.values.rate.toFixed(6)) : 0,
    messages_sent: m.slo_messages_sent ? m.slo_messages_sent.values.count : 0,
    sync_p95_ms: m.slo_sync_duration ? Math.round(m.slo_sync_duration.values['p(95)'] || 0) : 0,
  });
}
