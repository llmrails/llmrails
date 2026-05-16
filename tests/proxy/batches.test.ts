import { randomUUID } from 'node:crypto';

import {
  PROVIDERS_URL,
  adminPost,
  adminPut,
  bearerAuthHeader,
  startIsolatedAdminApp,
  waitConfigPropagation,
} from '../utils/admin.js';
import { client } from '../utils/http.js';
import {
  OpenAiMockUpstream,
  buildOpenAiProviderConfig,
  startOpenAiMockUpstream,
} from '../utils/mock-upstream.js';
import { proxyAuthHeader, proxyPost, proxyUrl } from '../utils/proxy.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_batches_proxy';
const PROXY_KEY = 'sk-proxy-batches-authorized';
const UPSTREAM_API_KEY = 'upstream-key-batches';

describe('proxy /v1/batches', () => {
  let server: App | undefined;
  let upstream: OpenAiMockUpstream | undefined;
  let providerId = '';

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
    upstream = await startOpenAiMockUpstream();
    const auth = bearerAuthHeader(ADMIN_KEY);

    providerId = `batches-provider-${randomUUID()}`;
    const provResp = await adminPut(
      `${PROVIDERS_URL}/${providerId}`,
      {
        name: providerId,
        type: 'openai',
        config: buildOpenAiProviderConfig(upstream.apiBase, UPSTREAM_API_KEY),
      },
      auth,
    );
    expect(provResp.status).toBe(201);

    // Batches do not key off models; the proxy api key just needs to
    // exist with no model allowlist restriction (empty array = no
    // model gating since the model field doesn't appear in batch
    // requests).
    const keyResp = await adminPost(
      '/apikeys',
      { key: PROXY_KEY, allowed_models: [] },
      auth,
    );
    expect(keyResp.status).toBe(201);

    await waitConfigPropagation();
  });

  afterEach(async () => {
    await upstream?.close();
    await server?.exit();
  });

  test('create batch forwards JSON to upstream and returns envelope', async () => {
    upstream?.configure({
      batches: {
        body: {
          id: 'batch_42',
          object: 'batch',
          endpoint: '/v1/chat/completions',
          input_file_id: 'file-input',
          status: 'validating',
          completion_window: '24h',
          created_at: 1,
        },
      },
    });

    const resp = await proxyPost(
      '/v1/batches',
      {
        input_file_id: 'file-input',
        endpoint: '/v1/chat/completions',
        completion_window: '24h',
      },
      PROXY_KEY,
    );

    expect(resp.status).toBe(200);
    expect(resp.data.id).toBe('batch_42');
    expect(resp.data.status).toBe('validating');

    const recorded = upstream?.takeRecordedRequests() ?? [];
    expect(recorded).toHaveLength(1);
    expect(recorded[0]?.url).toBe('/v1/batches');
    expect(recorded[0]?.method).toBe('POST');
    expect(recorded[0]?.headers.authorization).toBe(
      `Bearer ${UPSTREAM_API_KEY}`,
    );
    expect(
      (recorded[0]?.bodyJson as { input_file_id: string }).input_file_id,
    ).toBe('file-input');
  });

  test('list batches forwards GET and returns list envelope', async () => {
    upstream?.configure({
      batches: {
        body: {
          object: 'list',
          data: [
            {
              id: 'batch_a',
              object: 'batch',
              status: 'completed',
              endpoint: '/v1/chat/completions',
              completion_window: '24h',
              created_at: 1,
              input_file_id: 'file-a',
            },
          ],
          has_more: false,
        },
      },
    });

    const resp = await client.get(proxyUrl('/v1/batches'), {
      headers: proxyAuthHeader(PROXY_KEY),
    });
    expect(resp.status).toBe(200);
    expect(resp.data.object).toBe('list');
    expect(resp.data.data[0].id).toBe('batch_a');

    const recorded = upstream?.takeRecordedRequests() ?? [];
    expect(recorded).toHaveLength(1);
    expect(recorded[0]?.method).toBe('GET');
    expect(recorded[0]?.url).toBe('/v1/batches');
  });

  test('get one + cancel hit the right upstream paths', async () => {
    upstream?.configure({
      batches: {
        body: {
          id: 'batch_xyz',
          object: 'batch',
          status: 'in_progress',
          endpoint: '/v1/chat/completions',
          completion_window: '24h',
          created_at: 1,
          input_file_id: 'file-input',
        },
      },
    });

    const getResp = await client.get(proxyUrl('/v1/batches/batch_xyz'), {
      headers: proxyAuthHeader(PROXY_KEY),
    });
    expect(getResp.status).toBe(200);
    expect(getResp.data.id).toBe('batch_xyz');

    const cancelResp = await proxyPost(
      '/v1/batches/batch_xyz/cancel',
      {},
      PROXY_KEY,
    );
    expect(cancelResp.status).toBe(200);

    const recorded = upstream?.takeRecordedRequests() ?? [];
    expect(recorded).toHaveLength(2);
    expect(recorded[0]?.method).toBe('GET');
    expect(recorded[0]?.url).toBe('/v1/batches/batch_xyz');
    expect(recorded[1]?.method).toBe('POST');
    expect(recorded[1]?.url).toBe('/v1/batches/batch_xyz/cancel');
  });

  test('no openai provider configured → 501 no_batches_provider', async () => {
    // Re-isolate a server without any provider so the batches
    // handler can't resolve one. Tear down the suite-scoped server
    // first; afterEach will close it again no-op.
    await server?.exit();
    server = await startIsolatedAdminApp(ADMIN_KEY);
    const auth = bearerAuthHeader(ADMIN_KEY);
    const keyResp = await adminPost(
      '/apikeys',
      { key: PROXY_KEY, allowed_models: [] },
      auth,
    );
    expect(keyResp.status).toBe(201);
    await waitConfigPropagation();

    const resp = await proxyPost(
      '/v1/batches',
      { input_file_id: 'file-x', endpoint: '/v1/chat/completions' },
      PROXY_KEY,
    );
    expect(resp.status).toBe(501);
    expect(resp.data.error.code).toBe('no_batches_provider');
  });
});
