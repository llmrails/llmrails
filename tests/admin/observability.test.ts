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

const ADMIN_KEY = 'test_admin_key_obs';
const PROXY_KEY = 'sk-obs-key';
const UPSTREAM_MODEL = 'obs-model';

describe('admin observability', () => {
  let server: App | undefined;
  let upstream: OpenAiMockUpstream | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => {
    await upstream?.close();
    upstream = undefined;
    await server?.exit();
  });

  test('summary endpoint returns lifetime counters', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet('/observability/summary', auth);
    expect(resp.status).toBe(200);
    expect(resp.data.lifetime).toBeDefined();
    expect(typeof resp.data.lifetime.total_requests).toBe('number');
    expect(typeof resp.data.lifetime.total_input_tokens).toBe('number');
    expect(typeof resp.data.lifetime.total_output_tokens).toBe('number');
  });

  test('summary counters advance after a successful proxy call', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);

    upstream = await startOpenAiMockUpstream();
    const providerId = `obs-${randomUUID()}`;
    await adminPut(
      `${PROVIDERS_URL}/${providerId}`,
      {
        name: providerId,
        type: 'openai',
        config: buildOpenAiProviderConfig(upstream.apiBase, 'k'),
      },
      auth,
    );
    const modelName = `obs-model-${randomUUID()}`;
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

    const before = await adminGet('/observability/summary', auth);
    const baselineRequests = before.data.lifetime.total_requests;

    const call = await proxyPost(
      '/v1/chat/completions',
      {
        model: modelName,
        messages: [{ role: 'user', content: 'observability call' }],
      },
      PROXY_KEY,
    );
    expect(call.status).toBe(200);

    await new Promise((resolve) => setTimeout(resolve, 500));

    const after = await adminGet('/observability/summary', auth);
    expect(after.data.lifetime.total_requests).toBeGreaterThanOrEqual(
      baselineRequests + 1,
    );
    expect(after.data.lifetime.total_input_tokens).toBeGreaterThanOrEqual(10);
    expect(after.data.lifetime.total_output_tokens).toBeGreaterThanOrEqual(8);
  }, 15_000);

  test('providers endpoint reports each configured provider', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);

    upstream = await startOpenAiMockUpstream();
    const providerId = `obs-prov-${randomUUID()}`;
    await adminPut(
      `${PROVIDERS_URL}/${providerId}`,
      {
        name: providerId,
        type: 'openai',
        config: buildOpenAiProviderConfig(upstream.apiBase, 'k'),
      },
      auth,
    );
    await waitConfigPropagation();

    const resp = await adminGet('/observability/providers', auth);
    expect(resp.status).toBe(200);
    expect(resp.data.total).toBe(1);
    const entry = resp.data.list[0];
    expect(entry.provider_name).toBe(providerId);
    expect(['healthy', 'degraded', 'down', 'unknown']).toContain(entry.state);
  });
});
