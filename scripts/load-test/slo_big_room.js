// SLO 场景 2：大房间成员 fanout（成员注册/入房 → 全员并发发送 → sync 收事件）
//
// 复现方式：
//   BASE_URL=http://127.0.0.1:8008 ROOM_MEMBERS=30 SEND_ITERS=5 SEND_INTERVAL_MS=100 \
//     RESULT_FILE=/tmp/big-room.json k6 run scripts/load-test/slo_big_room.js
//
// 本地默认 30 成员校准脚本与基线；staging 把 ROOM_MEMBERS 调至 1000（注册/邀请/入房为 setup 阶段
// 成本，会被单独计量；压测值只看 send/sync 指标）。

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

const ROOM_MEMBERS = Number(__ENV.ROOM_MEMBERS || 30);
const SEND_ITERS = Number(__ENV.SEND_ITERS || 5);
const SEND_INTERVAL_MS = Number(__ENV.SEND_INTERVAL_MS || 100);

const sendDuration = new Trend('slo_send_duration', true);
const syncDuration = new Trend('slo_bigroom_sync_duration', true);
const sendOk = new Rate('slo_send_ok');
const messagesSent = new Counter('slo_messages_sent');
const eventsObserved = new Counter('slo_events_observed');

export const options = {
  setupTimeout: '2m',
  summaryTrendStats: ['avg', 'min', 'med', 'max', 'p(90)', 'p(95)', 'p(99)'],
  scenarios: {
    big_room: {
      executor: 'per-vu-iterations',
      vus: ROOM_MEMBERS,
      iterations: 1,
      maxDuration: '5m',
      gracefulStop: '10s',
    },
  },
  thresholds: {
    http_req_failed: ['rate<0.01'],
    slo_send_ok: ['rate>0.99'],
  },
};

export function setup() {
  const owner = registerUser('slo_big_owner');
  const roomId = createRoom(owner.token, { name: 'slo-big-room' });
  const members = [];
  for (let i = 0; i < ROOM_MEMBERS - 1; i += 1) {
    const user = registerUser(`slo_big_m${i}`);
    inviteUser(owner.token, roomId, user.user_id);
    joinRoom(user.token, roomId);
    const since = initialSync(user.token);
    members.push({ token: user.token, since });
  }
  const ownerSince = initialSync(owner.token);
  return { roomId, ownerToken: owner.token, ownerSince, members };
}

export default function (data) {
  const isOwner = __VU === 1;
  let member;
  if (isOwner) {
    member = { token: data.ownerToken, since: data.ownerSince };
  } else {
    const index = (__VU - 2) % data.members.length;
    member = data.members[index];
  }

  for (let i = 0; i < SEND_ITERS; i += 1) {
    const res = sendMessage(member.token, data.roomId, `big-room vu=${__VU} iter=${i}`);
    const ok = check(res, { 'send 200': (r) => r.status === 200 });
    sendOk.add(ok);
    sendDuration.add(res.timings.duration);
    if (ok) {
      messagesSent.add(1);
    }
    sleep(SEND_INTERVAL_MS / 1000);
  }

  // 发送结束后做一次增量 sync，统计单成员可见的事件数量（粗略 fanout 覆盖率输入）。
  const res = http.get(
    `${BASE_URL}/_matrix/client/v3/sync?since=${encodeURIComponent(member.since)}&timeout=0`,
    { headers: authHeaders(member.token), tags: { op: 'bigroom_sync' } },
  );
  check(res, { 'sync 200': (r) => r.status === 200 });
  syncDuration.add(res.timings.duration);
  if (res.status === 200) {
    const body = res.json();
    const joined = body.rooms && body.rooms.join ? body.rooms.join[data.roomId] : null;
    const events = joined && joined.timeline && joined.timeline.events ? joined.timeline.events.length : 0;
    eventsObserved.add(events);
  }
}

export function handleSummary(data) {
  const m = data.metrics;
  return writeSummary(data, {
    scenario: 'big_room',
    room_members: ROOM_MEMBERS,
    send_iters: SEND_ITERS,
    expected_messages: ROOM_MEMBERS * SEND_ITERS,
    send_p95_ms: m.slo_send_duration ? Math.round(m.slo_send_duration.values['p(95)'] || 0) : 0,
    send_p99_ms: m.slo_send_duration ? Math.round(m.slo_send_duration.values['p(99)'] || 0) : 0,
    send_ok_rate: m.slo_send_ok ? Number(m.slo_send_ok.values.rate.toFixed(6)) : 0,
    messages_sent: m.slo_messages_sent ? m.slo_messages_sent.values.count : 0,
    events_observed_total: m.slo_events_observed ? m.slo_events_observed.values.count : 0,
    sync_p95_ms: m.slo_bigroom_sync_duration ? Math.round(m.slo_bigroom_sync_duration.values['p(95)'] || 0) : 0,
    sync_p99_ms: m.slo_bigroom_sync_duration ? Math.round(m.slo_bigroom_sync_duration.values['p(99)'] || 0) : 0,
  });
}
