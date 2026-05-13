import {
  adminGet,
  adminPut,
  bearerAuthHeader,
  startIsolatedAdminApp,
} from '../utils/admin.js';
import { client } from '../utils/http.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_settings';
const RUNTIME_PATH = '/settings/runtime';

describe('admin runtime settings', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('default settings expose all sections', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet(RUNTIME_PATH, auth);
    expect(resp.status).toBe(200);
    expect(resp.data.logging.ring_capacity).toBe(10_000);
    expect(resp.data.logging.sample_rate).toBe(0);
    expect(resp.data.logging.audit_ring_capacity).toBe(2_000);
    expect(resp.data.operations.webhook_max_retries).toBe(3);
    expect(resp.data.operations.webhook_backoff_max_secs).toBe(60);
    expect(resp.data.operations.health_probe_interval_secs).toBe(30);
  });

  test('put roundtrips and is reflected in subsequent get', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const next = {
      logging: {
        ring_capacity: 5_000,
        sample_rate: 0.25,
        audit_ring_capacity: 1_000,
      },
      operations: {
        webhook_max_retries: 5,
        webhook_backoff_max_secs: 120,
        health_probe_interval_secs: 15,
      },
    };

    const putResp = await adminPut(RUNTIME_PATH, next, auth);
    expect(putResp.status).toBe(200);
    expect(putResp.data.logging.ring_capacity).toBe(5_000);

    const getResp = await adminGet(RUNTIME_PATH, auth);
    expect(getResp.data.logging.sample_rate).toBe(0.25);
    expect(getResp.data.operations.webhook_max_retries).toBe(5);
  });

  test('partial put fills in defaults for omitted sections', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPut(
      RUNTIME_PATH,
      { operations: { webhook_max_retries: 1, webhook_backoff_max_secs: 5, health_probe_interval_secs: 5 } },
      auth,
    );
    expect(resp.status).toBe(200);
    expect(resp.data.logging.ring_capacity).toBe(10_000);
    expect(resp.data.operations.webhook_max_retries).toBe(1);
  });

  test('rejects out-of-range sample_rate', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPut(
      RUNTIME_PATH,
      { logging: { sample_rate: 1.5 } },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects ring_capacity below schema minimum', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPut(
      RUNTIME_PATH,
      { logging: { ring_capacity: 0 } },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects webhook_max_retries above schema maximum', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPut(
      RUNTIME_PATH,
      { operations: { webhook_max_retries: 100 } },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects unknown top-level keys', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPut(RUNTIME_PATH, { mystery: {} }, auth);
    expect(resp.status).toBe(400);
  });

  test('rejects malformed json bodies', async () => {
    const resp = await client.put(
      'http://127.0.0.1:3001/llmrails/admin/settings/runtime',
      '{"logging":',
      {
        headers: {
          ...bearerAuthHeader(ADMIN_KEY),
          'Content-Type': 'application/json',
        },
      },
    );
    expect(resp.status).toBe(400);
  });
});
