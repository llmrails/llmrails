import { randomUUID } from 'node:crypto';

import {
  MODELS_URL,
  PROVIDERS_URL,
  ROUTES_URL,
  adminDelete,
  adminGet,
  adminPost,
  adminPut,
  bearerAuthHeader,
  extractIdFromStorageKey,
  startIsolatedAdminApp,
} from '../utils/admin.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_routes';

const ensureProviderAndModel = async (
  auth: Record<string, string>,
  modelName: string,
) => {
  const providerId = `route-provider-${randomUUID()}`;
  const providerResp = await adminPut(
    `${PROVIDERS_URL}/${providerId}`,
    {
      name: providerId,
      type: 'openai',
      config: { api_key: 'unused-for-route-crud' },
    },
    auth,
  );
  expect(providerResp.status).toBe(201);

  const modelResp = await adminPost(
    MODELS_URL,
    { name: modelName, provider_id: providerId, model: 'upstream-model' },
    auth,
  );
  expect(modelResp.status).toBe(201);
  return { providerId, modelKey: modelResp.data.key as string };
};

describe('admin routes', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('fallback route crud', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const modelA = `route-model-a-${randomUUID()}`;
    const modelB = `route-model-b-${randomUUID()}`;

    await ensureProviderAndModel(auth, modelA);
    await ensureProviderAndModel(auth, modelB);

    const createResp = await adminPost(
      ROUTES_URL,
      {
        name: 'smart-fallback',
        strategy: 'fallback',
        attempts: [{ model_name: modelA }, { model_name: modelB }],
        retry_policy: { max_attempts: 2, retry_on: ['timeout', 'network'] },
      },
      auth,
    );
    expect(createResp.status).toBe(201);
    const id = extractIdFromStorageKey(createResp.data.key);

    const getResp = await adminGet(`${ROUTES_URL}/${id}`, auth);
    expect(getResp.status).toBe(200);
    expect(getResp.data.value.attempts).toHaveLength(2);
    expect(getResp.data.value.retry_policy.max_attempts).toBe(2);

    const updateResp = await adminPut(
      `${ROUTES_URL}/${id}`,
      {
        name: 'smart-fallback',
        strategy: 'fallback',
        attempts: [{ model_name: modelB }],
      },
      auth,
    );
    expect(updateResp.status).toBe(200);
    expect(updateResp.data.value.attempts).toHaveLength(1);

    const deleteResp = await adminDelete(`${ROUTES_URL}/${id}`, auth);
    expect(deleteResp.status).toBe(200);
    expect(deleteResp.data.deleted).toBe(1);
  });

  test('weighted route requires existing models', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const realModel = `route-real-${randomUUID()}`;
    await ensureProviderAndModel(auth, realModel);

    const resp = await adminPost(
      ROUTES_URL,
      {
        name: 'weighted-missing',
        strategy: 'weighted',
        attempts: [
          { model_name: realModel, weight: 70 },
          { model_name: `nope-${randomUUID()}`, weight: 30 },
        ],
      },
      auth,
    );
    expect(resp.status).toBe(400);
    expect(String(resp.data.error_msg)).toContain('unknown model');
  });

  test('rejects duplicate route names', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const modelName = `route-dup-${randomUUID()}`;
    await ensureProviderAndModel(auth, modelName);

    const first = await adminPost(
      ROUTES_URL,
      { name: 'duplicate-route', attempts: [{ model_name: modelName }] },
      auth,
    );
    expect(first.status).toBe(201);

    const second = await adminPost(
      ROUTES_URL,
      { name: 'duplicate-route', attempts: [{ model_name: modelName }] },
      auth,
    );
    expect(second.status).toBe(400);
    expect(second.data.error_msg).toBe('Route name already exists');
  });

  test('rejects bad strategy via schema', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const modelName = `route-bad-${randomUUID()}`;
    await ensureProviderAndModel(auth, modelName);

    const resp = await adminPost(
      ROUTES_URL,
      {
        name: 'bad-strategy',
        strategy: 'round_robin',
        attempts: [{ model_name: modelName }],
      },
      auth,
    );
    expect(resp.status).toBe(400);
    expect(String(resp.data.error_msg)).toContain('strategy');
  });

  test('rejects empty attempts list', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);

    const resp = await adminPost(
      ROUTES_URL,
      { name: 'empty-attempts', attempts: [] },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('cache + guardrails are persisted', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const modelName = `route-cache-${randomUUID()}`;
    await ensureProviderAndModel(auth, modelName);

    const resp = await adminPost(
      ROUTES_URL,
      {
        name: 'cached-route',
        attempts: [{ model_name: modelName }],
        cache: { enabled: true, ttl_seconds: 60, ignore_fields: ['user'] },
        guardrails: {
          input: [{ kind: 'max_tokens', max_tokens: 256 }],
          output: [{ kind: 'pii_redact', categories: ['email'] }],
        },
      },
      auth,
    );
    expect(resp.status).toBe(201);
    const id = extractIdFromStorageKey(resp.data.key);

    const getResp = await adminGet(`${ROUTES_URL}/${id}`, auth);
    expect(getResp.data.value.cache.ttl_seconds).toBe(60);
    expect(getResp.data.value.guardrails.input[0].kind).toBe('max_tokens');
    expect(getResp.data.value.guardrails.output[0].kind).toBe('pii_redact');
  });
});
