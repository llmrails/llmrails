import { randomUUID } from 'node:crypto';

import {
  MODELS_URL,
  PRICING_URL,
  PROVIDERS_URL,
  adminGet,
  adminPost,
  adminPut,
  bearerAuthHeader,
  extractIdFromStorageKey,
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

const ADMIN_KEY = 'test_admin_key_spend';
const PROXY_KEY = 'sk-spend';
const UPSTREAM_MODEL = 'spend-model';

describe('admin spend endpoint', () => {
  let server: App | undefined;
  let upstream: OpenAiMockUpstream | undefined;
  let apiKeyId = '';
  let modelId = '';
  let providerId = '';

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
    upstream = await startOpenAiMockUpstream();
    const auth = bearerAuthHeader(ADMIN_KEY);

    providerId = `spend-prov-${randomUUID()}`;
    await adminPut(
      `${PROVIDERS_URL}/${providerId}`,
      {
        name: providerId,
        type: 'openai',
        config: buildOpenAiProviderConfig(upstream.apiBase, 'k'),
      },
      auth,
    );

    const modelName = `spend-model-${randomUUID()}`;
    const modelResp = await adminPost(
      MODELS_URL,
      { name: modelName, provider_id: providerId, model: UPSTREAM_MODEL },
      auth,
    );
    modelId = extractIdFromStorageKey(modelResp.data.key);

    await adminPost(
      PRICING_URL,
      { model: UPSTREAM_MODEL, input_per_1m_usd: 1, output_per_1m_usd: 2 },
      auth,
    );

    const keyResp = await adminPost(
      '/apikeys',
      { key: PROXY_KEY, allowed_models: [modelName] },
      auth,
    );
    apiKeyId = extractIdFromStorageKey(keyResp.data.key);

    await waitConfigPropagation();

    const call = await proxyPost(
      '/v1/chat/completions',
      { model: modelName, messages: [{ role: 'user', content: 'spend test' }] },
      PROXY_KEY,
    );
    expect(call.status).toBe(200);
    await new Promise((resolve) => setTimeout(resolve, 500));
  });

  afterEach(async () => {
    await upstream?.close();
    upstream = undefined;
    await server?.exit();
  });

  test('daily report contains key / model / provider rows', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet('/spend/daily', auth);
    expect(resp.status).toBe(200);
    const kinds = (
      resp.data.list as Array<{ scope_kind: string; scope_id: string }>
    ).map((r) => r.scope_kind);
    expect(kinds).toContain('key');
    expect(kinds).toContain('model');
    expect(kinds).toContain('provider');
  });

  test('filters by scope_kind=key narrow to one row', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet('/spend/daily?scope_kind=key', auth);
    expect(resp.status).toBe(200);
    expect(resp.data.total).toBe(1);
    expect(resp.data.list[0].scope_kind).toBe('key');
    expect(resp.data.list[0].scope_id).toBe(apiKeyId);
  });

  test('filters by scope_kind+scope_id narrow to the specified model', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet(
      `/spend/daily?scope_kind=model&scope_id=${modelId}`,
      auth,
    );
    expect(resp.status).toBe(200);
    expect(resp.data.total).toBe(1);
    expect(resp.data.list[0].scope_id).toBe(modelId);
  });

  test('monthly period rolls up the same data', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet('/spend/monthly', auth);
    expect(resp.status).toBe(200);
    expect(resp.data.list.length).toBeGreaterThanOrEqual(3);
    expect(
      (resp.data.list as Array<{ period: string }>).every(
        (r) => r.period === 'monthly',
      ),
    ).toBe(true);
  });

  test('unknown period returns 400', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet('/spend/yearly', auth);
    expect(resp.status).toBe(400);
    expect(String(resp.data.error_msg)).toContain('unknown period');
  });

  test('cluster status field is exposed alongside the data', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet('/spend/daily', auth);
    expect(resp.data.cluster).toBeDefined();
    expect(typeof resp.data.cluster.enabled).toBe('boolean');
    expect(typeof resp.data.cluster.peer_count).toBe('number');
  });
});
