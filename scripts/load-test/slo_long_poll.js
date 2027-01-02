// SLO 场景 1：长轮询并发（/sync?timeout=...）与消息投递
//
// 复现方式：
//   BASE_URL=http://127.0.0.1:8008 LONG_POLL_VUS=20 SENDER_VUS=2 DURATION=20s \
//     RESULT_FILE=/tmp/long-poll.json k6 run scripts/load-test/slo_long_poll.js
//
// 说明：本地默认 20 个长轮询连接用于校准；staging 压测把 LONG_POLL_VUS 调至 1000/10000
//（需对应调高文件描述符与连接池，并观察 DB 连接使用率）。

import http from 'k6/http';
import { check, sleep } from 'k6';
import { Counter, Rate, Trend } from 'k6/metrics';
import {
  BASE_URL,
  authHeaders,
  createRoom,
  initialSync,
  inviteUser,
  joinRoom,
  registerUser,
  sendMessage,
  writeSummary,
} from './lib.js';

const LONG_POLL_VUS = Number(__ENV.LONG_POLL_VUS || 20);
const SENDER_VUS = Number(__ENV.SENDER_VUS || 2);
const LONG_POLL_TIMEOUT_MS = Number(__ENV.LONG_POLL_TIMEOUT_MS || 10000);
const SEND_INTERVAL_MS = Number(__ENV.SEND_INTERVAL_MS || 250);

const syncDuration = new Trend('slo_sync_duration', true);
const sendDuration = new Trend('slo_send_duration', true);
const syncOk = new Rate('slo_sync_ok');
const sendOk = new Rate('slo_send_ok');
const syncResponses = new Counter('slo_sync_responses');
const messagesSent = new Counter('slo_messages_sent');

export const options = {
  setupTimeout: '2m',
  summaryTrendStats: ['avg', 'min', 'med', 'max', 'p(90)', 'p(95)', 'p(99)'],
  scenarios: {
    long_poll: {
      executor: 'constant-vus',
      vus: LONG_POLL_VUS + SENDER_VUS,
      duration: __ENV.DURATION || '20s',
      gracefulStop: '5s',
    },
  },
  thresholds: {
    http_req_failed: ['rate<0.01'],
    slo_send_ok: ['rate>0.99'],
    slo_sync_ok: ['rate>0.99'],
  },
};

export function setup() {
  const sender = registerUser('slo_lp_sender');
  const roomId = createRoom(sender.token, { name: 'slo-long-poll' });
  const receivers = [];
  for (let i = 0; i < LONG_POLL_VUS; i += 1) {
    const user = registerUser(`slo_lp_rx${i}`);
    inviteUser(sender.token, roomId, user.user_id);
    joinRoom(user.token, roomId);
    receivers.push({ token: user.token, since: initialSync(user.token) });
  }
  return { senderToken: sender.token, senderSince: initialSync(sender.token), roomId, receivers };
}

export default function (data) {
  if (__VU <= SENDER_VUS) {
    const res = sendMessage(data.senderToken, data.roomId, `long-poll workload vu=${__VU} iter=${__ITER}`);
    const ok = check(res, { 'send 200': (r) => r.status === 200 });
    sendOk.add(ok);
    sendDuration.add(res.timings.duration);
    if (ok) {
      messagesSent.add(1);
    }
    sleep(SEND_INTERVAL_MS / 1000);
    return;
  }

  const index = (__VU - SENDER_VUS - 1) % data.receivers.length;
  const receiver = data.receivers[index];
  const res = http.get(
    `${BASE_URL}/_matrix/client/v3/sync?since=${encodeURIComponent(receiver.since)}&timeout=${LONG_POLL_TIMEOUT_MS}`,
    { headers: authHeaders(receiver.token), tags: { op: 'long_poll' } },
  );
  // 长轮询连接数 × 超时：超时返回 200（空响应）也算成功；只有连接/服务错误才失败。
  const ok = check(res, { 'sync 200': (r) => r.status === 200 });
  syncOk.add(ok);
  syncDuration.add(res.timings.duration);
  if (ok) {
    syncResponses.add(1);
    const nextBatch = res.json('next_batch');
    if (nextBatch) {
      receiver.since = nextBatch;
    }
  } else {
    sleep(0.2);
  }
}

export function handleSummary(data) {
  const m = data.metrics;
  return writeSummary(data, {
    scenario: 'long_poll',
    long_poll_vus: LONG_POLL_VUS,
    sender_vus: SENDER_VUS,
    long_poll_timeout_ms: LONG_POLL_TIMEOUT_MS,
    send_interval_ms: SEND_INTERVAL_MS,
    sync_p95_ms: m.slo_sync_duration ? Math.round(m.slo_sync_duration.values['p(95)'] || 0) : 0,
    sync_p99_ms: m.slo_sync_duration ? Math.round(m.slo_sync_duration.values['p(99)'] || 0) : 0,
    send_p95_ms: m.slo_send_duration ? Math.round(m.slo_send_duration.values['p(95)'] || 0) : 0,
    send_p99_ms: m.slo_send_duration ? Math.round(m.slo_send_duration.values['p(99)'] || 0) : 0,
    messages_sent: m.slo_messages_sent ? m.slo_messages_sent.values.count : 0,
    sync_responses: m.slo_sync_responses ? m.slo_sync_responses.values.count : 0,
  });
}
