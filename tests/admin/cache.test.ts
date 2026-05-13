import { randomUUID } from 'node:crypto';

import {
  MODELS_URL,
  PROVIDERS_URL,
  ROUTES_URL,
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
import { proxyPost } from '../utils/proxy.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_cache';
const PROXY_KEY = 'sk-cache-proxy';
const UPSTREAM_MODEL = 'cache-upstream';
const CACHE_PURGE_URL = 'http://127.0.0.1:3001/llmrails/admin/cache/purge';

describe('cache hit / miss + purge', () => {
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

  const buildCachedRoute = async (auth: Record<string, string>) => {
    upstream = await startOpenAiMockUpstream();
    const providerId = `cache-prov-${randomUUID()}`;
    await adminPut(
      `${PROVIDERS_URL}/${providerId}`,
      {
        name: providerId,
        type: 'openai',
        config: buildOpenAiProviderConfig(upstream.apiBase, 'k'),
      },
      auth,
    );

    const modelName = `cache-model-${randomUUID()}`;
    await adminPost(
      MODELS_URL,
      { name: modelName, provider_id: providerId, model: UPSTREAM_MODEL },
      auth,
    );

    const routeName = `cached-route-${randomUUID()}`;
    await adminPost(
      ROUTES_URL,
      {
        name: routeName,
        attempts: [{ model_name: modelName }],
        cache: { enabled: true, ttl_seconds: 60 },
      },
      auth,
    );

    await adminPost(
      '/apikeys',
      { key: PROXY_KEY, allowed_models: [routeName] },
      auth,
    );

    await waitConfigPropagation();
    return { routeName };
  };

  test('identical request hits the cache on the second call', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const { routeName } = await buildCachedRoute(auth);

    const body = {
      model: routeName,
      messages: [{ role: 'user', content: 'cache key payload' }],
    };

    const first = await proxyPost('/v1/chat/completions', body, PROXY_KEY);
    expect(first.status).toBe(200);
    expect(first.headers['x-llmrails-cache']).not.toBe('hit');

    const second = await proxyPost('/v1/chat/completions', body, PROXY_KEY);
    expect(second.status).toBe(200);
    expect(second.headers['x-llmrails-cache']).toBe('hit');

    expect(upstream!.recordedRequests()).toHaveLength(1);
  }, 15_000);

  test('cache purge endpoint clears entries', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const { routeName } = await buildCachedRoute(auth);

    const body = {
      model: routeName,
      messages: [{ role: 'user', content: 'purgeable payload' }],
    };

    const first = await proxyPost('/v1/chat/completions', body, PROXY_KEY);
    expect(first.status).toBe(200);

    const purge = await client.post(
      CACHE_PURGE_URL,
      {},
      { headers: bearerAuthHeader(ADMIN_KEY) },
    );
    expect(purge.status).toBe(200);
    expect(purge.data.purged).toBeGreaterThanOrEqual(1);

    const afterPurge = await proxyPost(
      '/v1/chat/completions',
      body,
      PROXY_KEY,
    );
    expect(afterPurge.status).toBe(200);
    expect(afterPurge.headers['x-llmrails-cache']).not.toBe('hit');
    expect(upstream!.recordedRequests()).toHaveLength(2);
  }, 20_000);

  test('purge by route_name scopes the invalidation', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const { routeName } = await buildCachedRoute(auth);

    const body = {
      model: routeName,
      messages: [{ role: 'user', content: 'scoped purge' }],
    };

    const first = await proxyPost('/v1/chat/completions', body, PROXY_KEY);
    expect(first.status).toBe(200);

    const purgeOther = await client.post(
      `${CACHE_PURGE_URL}?route_name=non-existent-${randomUUID()}`,
      {},
      { headers: bearerAuthHeader(ADMIN_KEY) },
    );
    expect(purgeOther.status).toBe(200);
    expect(purgeOther.data.purged).toBe(0);

    // Cached entry still in place — second call still hits cache.
    const stillCached = await proxyPost(
      '/v1/chat/completions',
      body,
      PROXY_KEY,
    );
    expect(stillCached.headers['x-llmrails-cache']).toBe('hit');

    const purgeThis = await client.post(
      `${CACHE_PURGE_URL}?route_name=${routeName}`,
      {},
      { headers: bearerAuthHeader(ADMIN_KEY) },
    );
    expect(purgeThis.status).toBe(200);
    expect(purgeThis.data.purged).toBe(1);

    const afterScopedPurge = await proxyPost(
      '/v1/chat/completions',
      body,
      PROXY_KEY,
    );
    expect(afterScopedPurge.headers['x-llmrails-cache']).not.toBe('hit');
  }, 25_000);
});
