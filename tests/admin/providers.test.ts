import { randomUUID } from 'node:crypto';

import {
  MODELS_URL,
  PROVIDERS_URL,
  adminDelete,
  adminGet,
  adminPost,
  adminPut,
  bearerAuthHeader,
  extractIdFromStorageKey,
  startIsolatedAdminApp,
} from '../utils/admin.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_providers';

describe('admin providers', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('openai provider crud', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const id = `p-${randomUUID()}`;

    const created = await adminPut(
      `${PROVIDERS_URL}/${id}`,
      {
        name: 'openai-prod',
        type: 'openai',
        config: { api_key: 'sk-secret', api_base: 'https://api.openai.com/v1' },
      },
      auth,
    );
    expect(created.status).toBe(201);

    const got = await adminGet(`${PROVIDERS_URL}/${id}`, auth);
    expect(got.data.value.type).toBe('openai');
    expect(got.data.value.config.api_base).toBe('https://api.openai.com/v1');

    const updated = await adminPut(
      `${PROVIDERS_URL}/${id}`,
      {
        name: 'openai-prod',
        type: 'openai',
        config: {
          api_key: 'sk-secret',
          api_base: 'https://api.openai.com/v2',
        },
      },
      auth,
    );
    expect(updated.status).toBe(200);
    expect(updated.data.value.config.api_base).toBe(
      'https://api.openai.com/v2',
    );

    const del = await adminDelete(`${PROVIDERS_URL}/${id}`, auth);
    expect(del.status).toBe(200);
  });

  test('accepts every supported provider type', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const cases: Array<{ type: string; config: Record<string, unknown> }> = [
      { type: 'anthropic', config: { api_key: 'k' } },
      { type: 'azure', config: { api_key: 'k', api_base: 'https://x' } },
      {
        type: 'bedrock',
        config: {
          region: 'us-east-1',
          access_key_id: 'AKIA',
          secret_access_key: 's3cret',
        },
      },
      { type: 'cohere', config: { api_key: 'k' } },
      { type: 'deepseek', config: { api_key: 'k' } },
      { type: 'fireworks-ai', config: { api_key: 'k' } },
      { type: 'gemini', config: { api_key: 'k' } },
      { type: 'groq', config: { api_key: 'k' } },
      { type: 'xai', config: { api_key: 'k' } },
      { type: 'mistral', config: { api_key: 'k' } },
      { type: 'modelscope', config: { api_key: 'k' } },
      { type: 'openrouter', config: { api_key: 'k' } },
      { type: 'siliconflow', config: { api_key: 'k' } },
      { type: 'stepfun', config: { api_key: 'k' } },
      { type: 'moonshotai', config: { api_key: 'k' } },
      { type: 'zhipuai', config: { api_key: 'k' } },
    ];

    for (const c of cases) {
      const id = `p-${c.type.replace(/[^a-z0-9]/gi, '-')}-${randomUUID()}`;
      const resp = await adminPut(
        `${PROVIDERS_URL}/${id}`,
        { name: `n-${id}`, type: c.type, config: c.config },
        auth,
      );
      expect(resp.status, `provider type ${c.type}`).toBe(201);
    }
  });

  test('rejects unknown provider type', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      PROVIDERS_URL,
      { name: 'nope', type: 'pegasus', config: { api_key: 'k' } },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects azure config missing api_base', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      PROVIDERS_URL,
      {
        name: 'azure-missing',
        type: 'azure',
        config: { api_key: 'k' },
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects bedrock config missing required field', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      PROVIDERS_URL,
      {
        name: 'bedrock-missing',
        type: 'bedrock',
        config: { region: 'us-east-1' },
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects openai-compatible config with additional unknown field', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      PROVIDERS_URL,
      {
        name: 'openai-bad',
        type: 'openai',
        config: { api_key: 'k', api_base: 'https://x', custom: 'no' },
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('delete is blocked while models reference the provider', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const id = `p-${randomUUID()}`;
    await adminPut(
      `${PROVIDERS_URL}/${id}`,
      { name: id, type: 'openai', config: { api_key: 'k' } },
      auth,
    );
    const model = await adminPost(
      MODELS_URL,
      { name: `m-${randomUUID()}`, provider_id: id, model: 'mock' },
      auth,
    );
    expect(model.status).toBe(201);

    const blocked = await adminDelete(`${PROVIDERS_URL}/${id}`, auth);
    expect(blocked.status).toBe(400);
    expect(String(blocked.data.error_msg)).toContain(
      'provider is still referenced',
    );

    // After we remove the model, the delete is allowed.
    const modelId = extractIdFromStorageKey(model.data.key);
    const removeModel = await adminDelete(`${MODELS_URL}/${modelId}`, auth);
    expect(removeModel.status).toBe(200);

    const ok = await adminDelete(`${PROVIDERS_URL}/${id}`, auth);
    expect(ok.status).toBe(200);
  });

  test('delete returns 404 for unknown provider id', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminDelete(
      `${PROVIDERS_URL}/${randomUUID()}`,
      auth,
    );
    expect(resp.status).toBe(404);
  });
});
