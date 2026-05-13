import { readFile, stat } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { dirname, resolve } from 'node:path';

import { client } from '../utils/http.js';
import {
  ADMIN_BASE_URL,
  ADMIN_PREFIX,
  adminDelete,
  adminGet,
  adminPost,
  adminPut,
  adminUrl,
  bearerAuthHeader,
  extractIdFromStorageKey,
  startIsolatedAdminApp,
} from '../utils/admin.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);
const SAMPLE_WASM = resolve(
  __dirname,
  '..',
  '..',
  'examples',
  'plugins',
  'header-injector',
  'target',
  'wasm32-unknown-unknown',
  'release',
  'header_injector.wasm',
);

async function readSample(): Promise<Buffer | null> {
  try {
    await stat(SAMPLE_WASM);
  } catch {
    return null;
  }
  return readFile(SAMPLE_WASM);
}

async function uploadFile(
  pluginId: string,
  file: Buffer,
  adminKey: string,
): Promise<{ status: number; data: unknown }> {
  const form = new FormData();
  form.append(
    'file',
    new Blob([new Uint8Array(file)], { type: 'application/wasm' }),
    'plugin.wasm',
  );
  const res = await fetch(
    `${ADMIN_BASE_URL}${ADMIN_PREFIX}/plugins/${pluginId}/upload`,
    {
      method: 'POST',
      headers: { Authorization: `Bearer ${adminKey}` },
      body: form,
    },
  );
  const text = await res.text();
  let data: unknown = text;
  try {
    data = JSON.parse(text);
  } catch {
    // non-JSON body keeps the raw text
  }
  return { status: res.status, data };
}

describe('admin plugins', () => {
  let server: App | undefined;
  let sample: Buffer | null;

  beforeAll(async () => {
    sample = await readSample();
    if (!sample) {
      console.warn(
        `skipping plugin e2e: build the sample with\n  cargo build --target wasm32-unknown-unknown --release --manifest-path examples/plugins/header-injector/Cargo.toml`,
      );
    }
  });

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('crud_basics', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);

    const before = await adminGet('/plugins', auth);
    expect(before.status).toBe(200);
    expect(before.data.total).toBe(0);

    const created = await adminPost(
      '/plugins',
      {
        name: 'crud-test',
        kind: 'wasm',
        source: { type: 'bytes', bytes_base64: 'AGFzbQEAAAA=' },
        hooks: ['on_request_received'],
        enabled: false,
      },
      auth,
    );
    expect(created.status).toBe(201);
    const id = extractIdFromStorageKey(created.data.key);

    const list = await adminGet('/plugins', auth);
    expect(list.data.total).toBe(1);

    const updated = await adminPut(
      `/plugins/${id}`,
      {
        name: 'crud-test',
        kind: 'wasm',
        source: { type: 'bytes', bytes_base64: 'AGFzbQEAAAA=' },
        hooks: ['on_request_received'],
        enabled: true,
        timeout_ms: 200,
      },
      auth,
    );
    expect(updated.status).toBe(200);
    expect(updated.data.value.timeout_ms).toBe(200);

    const del = await adminDelete(`/plugins/${id}`, auth);
    expect(del.status).toBe(200);
  });

  test('upload_replaces_bytes', async () => {
    if (!sample) return;
    const auth = bearerAuthHeader(ADMIN_KEY);

    const created = await adminPost(
      '/plugins',
      {
        name: 'upload-test',
        kind: 'wasm',
        source: { type: 'bytes', bytes_base64: 'AGFzbQEAAAA=' },
        hooks: ['on_request_received'],
        enabled: false,
      },
      auth,
    );
    expect(created.status).toBe(201);
    const id = extractIdFromStorageKey(created.data.key);

    const uploaded = await uploadFile(id, sample, ADMIN_KEY);
    expect(uploaded.status).toBe(200);
    expect((uploaded.data as { size: number }).size).toBe(sample.length);
    expect((uploaded.data as { sha256: string }).sha256).toMatch(
      /^[a-f0-9]{64}$/,
    );

    const after = await adminGet(`/plugins/${id}`, auth);
    expect(after.data.value.source.type).toBe('bytes');
    // The placeholder was 12 base64 chars (8 raw bytes); replaced bytes
    // are much larger, so the encoded length is well past that.
    expect(after.data.value.source.bytes_base64.length).toBeGreaterThan(1000);
  });

  test('test_endpoint_runs_uploaded_plugin', async () => {
    if (!sample) return;
    const auth = bearerAuthHeader(ADMIN_KEY);

    const created = await adminPost(
      '/plugins',
      {
        name: 'test-endpoint',
        kind: 'wasm',
        source: { type: 'bytes', bytes_base64: 'AGFzbQEAAAA=' },
        hooks: ['on_request_received'],
        enabled: true,
        config: {
          tenant_classes: { acme: 'enterprise' },
        },
      },
      auth,
    );
    expect(created.status).toBe(201);
    const id = extractIdFromStorageKey(created.data.key);

    const uploaded = await uploadFile(id, sample, ADMIN_KEY);
    expect(uploaded.status).toBe(200);

    // Give the etcd watch + reconcile a moment.
    await new Promise((r) => setTimeout(r, 250));

    const testResp = await client.post(
      adminUrl(`/plugins/${id}/test`),
      {
        method: 'POST',
        path: '/v1/chat/completions',
        headers: { 'x-tenant': 'acme' },
        api_key_id: 'k_test',
      },
      { headers: auth },
    );
    // If the test build doesn't have wasm-plugins, the endpoint returns 501.
    if (testResp.status === 501) {
      console.warn(
        'skipping wasm runtime assertion: llmrails built without wasm-plugins feature',
      );
      return;
    }
    expect(testResp.status).toBe(200);
    const body = testResp.data as {
      outcome: string;
      decision:
        | { decision: 'continue' }
        | { decision: 'mutate'; set_headers: [string, string][] };
    };
    expect(body.outcome).toBe('mutate');
    expect(body.decision.decision).toBe('mutate');
    if (body.decision.decision === 'mutate') {
      expect(body.decision.set_headers).toContainEqual([
        'x-tenant-class',
        'enterprise',
      ]);
    }
  });

  test('events_endpoint_returns_empty_when_no_traffic', async () => {
    if (!sample) return;
    const auth = bearerAuthHeader(ADMIN_KEY);

    const created = await adminPost(
      '/plugins',
      {
        name: 'events-test',
        kind: 'wasm',
        source: { type: 'bytes', bytes_base64: 'AGFzbQEAAAA=' },
        hooks: ['on_request_received'],
        enabled: false,
      },
      auth,
    );
    const id = extractIdFromStorageKey(created.data.key);

    const eventsResp = await adminGet(`/plugins/${id}/events`, auth);
    if (eventsResp.status === 501) {
      console.warn('skipping events assertion: built without wasm-plugins');
      return;
    }
    expect(eventsResp.status).toBe(200);
    expect((eventsResp.data as { events: unknown[] }).events).toEqual([]);
  });
});
