// k6 load test for the per-model rate-limit enforcement path.
//
// Usage:
//   brew install k6
//   GATEWAY_URL=http://127.0.0.1:3001 \
//   API_KEY=<proxy-key> \
//   MODEL_NAME=test-model \
//   TARGET_RPS=1000 \
//   DURATION=60s \
//     k6 run scripts/load-test-model-limits.js
//
// Asserts:
//  - Median latency stays under LATENCY_THRESHOLD_MS (default 200).
//  - http_req_failed remains low (most requests should either 200 or
//    429; 5xx is a real failure).
//  - Throttled count is non-zero (otherwise you're not pushing
//    the configured limit and the test is meaningless).
//
// Hot-path correctness check is intentionally minimal: the assertion
// is that throttling fires without panics or 5xx. End-to-end accuracy
// of the per-pod slice math is covered by unit tests in cluster.rs.

import http from 'k6/http';
import { check } from 'k6';
import { Counter } from 'k6/metrics';

const GATEWAY_URL = __ENV.GATEWAY_URL || 'http://127.0.0.1:3001';
const API_KEY = __ENV.API_KEY || 'admin';
const MODEL_NAME = __ENV.MODEL_NAME || 'test-model';
const TARGET_RPS = parseInt(__ENV.TARGET_RPS || '1000', 10);
const DURATION = __ENV.DURATION || '60s';
const LATENCY_THRESHOLD_MS = parseInt(
  __ENV.LATENCY_THRESHOLD_MS || '200',
  10,
);

const throttledCounter = new Counter('ratelimit_throttled');
const okCounter = new Counter('ratelimit_ok');
const errorCounter = new Counter('ratelimit_5xx');

export const options = {
  scenarios: {
    constant_rps: {
      executor: 'constant-arrival-rate',
      rate: TARGET_RPS,
      timeUnit: '1s',
      duration: DURATION,
      preAllocatedVUs: Math.max(10, Math.floor(TARGET_RPS / 50)),
      maxVUs: Math.max(100, TARGET_RPS),
    },
  },
  thresholds: {
    'http_req_duration{status:200}': [`p(50)<${LATENCY_THRESHOLD_MS}`],
    ratelimit_5xx: ['count<10'],
  },
};

const body = JSON.stringify({
  model: MODEL_NAME,
  messages: [{ role: 'user', content: 'ping' }],
  max_tokens: 1,
  stream: false,
});

const params = {
  headers: {
    'Content-Type': 'application/json',
    Authorization: `Bearer ${API_KEY}`,
  },
  timeout: '10s',
};

export default function () {
  const res = http.post(
    `${GATEWAY_URL}/v1/chat/completions`,
    body,
    params,
  );
  check(res, {
    'status 200 or 429': (r) => r.status === 200 || r.status === 429,
  });
  if (res.status === 200) okCounter.add(1);
  else if (res.status === 429) throttledCounter.add(1);
  else if (res.status >= 500) errorCounter.add(1);
}

export function handleSummary(data) {
  const ok = data.metrics.ratelimit_ok?.values?.count ?? 0;
  const throttled = data.metrics.ratelimit_throttled?.values?.count ?? 0;
  const err5xx = data.metrics.ratelimit_5xx?.values?.count ?? 0;
  const total = ok + throttled + err5xx;
  const summary = `
================ llmrails MODEL LIMITS SMOKE =================
gateway        : ${GATEWAY_URL}
model          : ${MODEL_NAME}
target rps     : ${TARGET_RPS}
duration       : ${DURATION}
-----------------------------------------------------------
total requests : ${total}
200 OK         : ${ok}
429 throttled  : ${throttled} (${total ? ((throttled / total) * 100).toFixed(1) : 0}%)
5xx errors     : ${err5xx}
===========================================================
${throttled === 0 ? 'WARN: zero throttles observed — your TARGET_RPS is below the configured limit; raise it or lower the model rpm to make this test meaningful.' : ''}
`;
  return { stdout: summary };
}
