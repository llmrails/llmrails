import { randomUUID } from 'node:crypto';

import {
  MODELS_URL,
  PROVIDERS_URL,
  adminGet,
  adminPost,
  adminPut,
  bearerAuthHeader,
  startIsolatedAdminApp,
  waitConfigPropagation,
} from '../utils/admin.js';
import {
  OpenAiMockUpstream,
  buildOpenAiProviderConfig,
  startOpenAiMockUpstream,
} from '../utils/mock-upstream.js';
import { proxyPost } from '../utils/proxy.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_logs';
const PROXY_KEY = 'sk-logs';
const UPSTREAM_MODEL = 'logs-model';

describe('admin /logs endpoint', () => {
  let server: App | undefined;
  let upstream: OpenAiMockUpstream | undefined;
  let modelName = '';

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
    upstream = await startOpenAiMockUpstream();
    const auth = bearerAuthHeader(ADMIN_KEY);

    const providerId = `logs-prov-${randomUUID()}`;
    await adminPut(
      `${PROVIDERS_URL}/${providerId}`,
      {
        name: providerId,
        type: 'openai',
        config: buildOpenAiProviderConfig(upstream.apiBase, 'k'),
      },
      auth,
    );

    modelName = `logs-model-${randomUUID()}`;
    await adminPost(
      MODELS_URL,
      { name: modelName, provider_id: providerId, model: UPSTREAM_MODEL },
      auth,
    );

    await adminPost(
      '/apikeys',
      { key: PROXY_KEY, allowed_models: [modelName] },
      auth,
    );

    await waitConfigPropagation();
  });

  afterEach(async () => {
    await upstream?.close();
    upstream = undefined;
    await server?.exit();
  });

  test('records successful request with full per-request metadata', async () => {
    const call = await proxyPost(
      '/v1/chat/completions',
      {
        model: modelName,
        messages: [{ role: 'user', content: 'logs check' }],
      },
      PROXY_KEY,
    );
    expect(call.status).toBe(200);
    await new Promise((resolve) => setTimeout(resolve, 500));

    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet('/logs', auth);
    expect(resp.status).toBe(200);
    expect(resp.data.total).toBeGreaterThanOrEqual(1);
    const ev = resp.data.list[0];
    expect(ev.requested_model).toBe(modelName);
    expect(ev.model_name).toBe(modelName);
    expect(ev.upstream_model).toBe(UPSTREAM_MODEL);
    expect(ev.input_tokens).toBeGreaterThan(0);
    expect(ev.output_tokens).toBeGreaterThan(0);
    expect(ev.status).toBe('ok');
    expect(ev.streamed).toBe(false);
  }, 15_000);

  test('filters by status=ok and status=error', async () => {
    await proxyPost(
      '/v1/chat/completions',
      {
        model: modelName,
        messages: [{ role: 'user', content: 'success path' }],
      },
      PROXY_KEY,
    );

    upstream!.configure({ status: 500 });
    await proxyPost(
      '/v1/chat/completions',
      {
        model: modelName,
        messages: [{ role: 'user', content: 'error path' }],
      },
      PROXY_KEY,
    );
    await new Promise((resolve) => setTimeout(resolve, 500));

    const auth = bearerAuthHeader(ADMIN_KEY);

    const oks = await adminGet('/logs?status=ok', auth);
    expect(
      (oks.data.list as Array<{ status: string }>).every(
        (e) => e.status === 'ok',
      ),
    ).toBe(true);
    expect(oks.data.total).toBeGreaterThanOrEqual(1);

    const errors = await adminGet('/logs?status=error', auth);
    expect(
      (errors.data.list as Array<{ status: string }>).every(
        (e) => e.status === 'error',
      ),
    ).toBe(true);
    expect(errors.data.total).toBeGreaterThanOrEqual(1);
  }, 20_000);

  test('limit + offset paginate the records', async () => {
    await Promise.all(
      Array.from({ length: 3 }, (_, i) =>
        proxyPost(
          '/v1/chat/completions',
          {
            model: modelName,
            messages: [{ role: 'user', content: `paging ${i}` }],
          },
          PROXY_KEY,
        ),
      ),
    );
    await new Promise((resolve) => setTimeout(resolve, 500));

    const auth = bearerAuthHeader(ADMIN_KEY);
    const page1 = await adminGet('/logs?limit=2&offset=0', auth);
    expect(page1.status).toBe(200);
    expect(page1.data.list).toHaveLength(2);

    const page2 = await adminGet('/logs?limit=2&offset=2', auth);
    expect(page2.data.list.length).toBeGreaterThanOrEqual(1);
  }, 20_000);

  test('filters by model_name', async () => {
    await proxyPost(
      '/v1/chat/completions',
      { model: modelName, messages: [{ role: 'user', content: 'filter' }] },
      PROXY_KEY,
    );
    await new Promise((resolve) => setTimeout(resolve, 500));

    const auth = bearerAuthHeader(ADMIN_KEY);
    const matched = await adminGet(`/logs?model_name=${modelName}`, auth);
    expect(matched.data.total).toBeGreaterThanOrEqual(1);

    const nope = await adminGet('/logs?model_name=does-not-exist', auth);
    expect(nope.data.total).toBe(0);
  }, 20_000);

  test('unknown status filter is rejected with 400', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet('/logs?status=maybe', auth);
    expect(resp.status).toBe(400);
    expect(String(resp.data.error_msg)).toContain('unknown status filter');
  });
});
