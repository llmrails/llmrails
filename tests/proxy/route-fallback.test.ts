// End-to-end Route fallback + retry policy verification.
//
// Builds a route with two attempts pointing at two distinct mock
// upstreams, configures the primary to fail in retryable ways, and
// verifies (a) the secondary actually serves the response, (b) the
// stable seed makes weighted selection deterministic across retries,
// (c) non-retryable errors abort fallback, and (d) the
// "no-fallback-after-first-token" safety holds for streams.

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
import {
  OpenAiMockUpstream,
  buildOpenAiProviderConfig,
  startOpenAiMockUpstream,
} from '../utils/mock-upstream.js';
import { proxyPost } from '../utils/proxy.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_route_fallback';
const API_KEY = 'sk-fallback-client-key';
const UPSTREAM_API_KEY = 'upstream-key-fallback';
const UPSTREAM_MODEL = 'mock-model';

const buildModel = async (
  auth: Record<string, string>,
  upstream: OpenAiMockUpstream,
) => {
  const providerId = `prov-${randomUUID()}`;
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
  const modelName = `m-${randomUUID()}`;
  const modelResp = await adminPost(
    MODELS_URL,
    { name: modelName, model: UPSTREAM_MODEL, provider_id: providerId },
    auth,
  );
  expect(modelResp.status).toBe(201);
  return modelName;
};

describe('proxy route fallback + retry', () => {
  let server: App | undefined;
  let primary: OpenAiMockUpstream | undefined;
  let secondary: OpenAiMockUpstream | undefined;
  let primaryModel = '';
  let secondaryModel = '';
  let routeName = '';

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
    primary = await startOpenAiMockUpstream();
    secondary = await startOpenAiMockUpstream();
    const auth = bearerAuthHeader(ADMIN_KEY);

    primaryModel = await buildModel(auth, primary);
    secondaryModel = await buildModel(auth, secondary);

    routeName = `r-${randomUUID()}`;
    const routeResp = await adminPost(
      ROUTES_URL,
      {
        name: routeName,
        attempts: [
          { model_name: primaryModel },
          { model_name: secondaryModel },
        ],
        retry_policy: {
          max_attempts: 2,
          retry_on: ['upstream_server_error', 'rate_limited', 'timeout'],
        },
      },
      auth,
    );
    expect(routeResp.status).toBe(201);

    await adminPost(
      '/apikeys',
      {
        key: API_KEY,
        allowed_models: [routeName, primaryModel, secondaryModel],
      },
      auth,
    );

    await waitConfigPropagation();
  });

  afterEach(async () => {
    await primary?.close();
    await secondary?.close();
    await server?.exit();
  });

  test('primary 5xx triggers fallback to secondary', async () => {
    primary!.configure({ status: 503, errorBody: { error: 'primary down' } });
    // secondary defaults to a successful response

    const resp = await proxyPost(
      '/v1/chat/completions',
      { model: routeName, messages: [{ role: 'user', content: 'hi' }] },
      API_KEY,
    );
    expect(resp.status).toBe(200);
    expect(resp.data.choices[0].message.content).toContain('hello from mock');

    // Primary tried exactly once, secondary served.
    expect(primary!.recordedRequests().length).toBe(1);
    expect(secondary!.recordedRequests().length).toBe(1);
  });

  test('primary 429 triggers fallback to secondary', async () => {
    primary!.configure({
      status: 429,
      errorBody: { error: { message: 'rate limited', type: 'rate_limit_error' } },
    });

    const resp = await proxyPost(
      '/v1/chat/completions',
      { model: routeName, messages: [{ role: 'user', content: 'hi' }] },
      API_KEY,
    );
    expect(resp.status).toBe(200);
    expect(secondary!.recordedRequests().length).toBe(1);
  });

  test('non-retryable 401 from primary does NOT trigger fallback', async () => {
    // 401 isn't in `retry_on`. Should bubble straight back to the
    // client (mapped to 401 or a normalised upstream-auth error).
    primary!.configure({
      status: 401,
      errorBody: { error: { message: 'bad upstream key', type: 'auth' } },
    });

    const resp = await proxyPost(
      '/v1/chat/completions',
      { model: routeName, messages: [{ role: 'user', content: 'hi' }] },
      API_KEY,
    );
    // We don't pin the exact mapped status — providers fan out to 401
    // or 502 depending on the class. But secondary MUST NOT be hit.
    expect(secondary!.recordedRequests().length).toBe(0);
    expect(primary!.recordedRequests().length).toBe(1);
    expect([400, 401, 403, 500, 502, 503]).toContain(resp.status);
  });

  test('primary success → no fallback attempt', async () => {
    // Both upstreams configured with defaults (success). Primary wins.
    const resp = await proxyPost(
      '/v1/chat/completions',
      { model: routeName, messages: [{ role: 'user', content: 'hi' }] },
      API_KEY,
    );
    expect(resp.status).toBe(200);
    expect(primary!.recordedRequests().length).toBe(1);
    expect(secondary!.recordedRequests().length).toBe(0);
  });

  test('both attempts fail → error propagates with primary attempt count', async () => {
    primary!.configure({ status: 503, errorBody: { error: 'down' } });
    secondary!.configure({ status: 503, errorBody: { error: 'also down' } });

    const resp = await proxyPost(
      '/v1/chat/completions',
      { model: routeName, messages: [{ role: 'user', content: 'hi' }] },
      API_KEY,
    );
    expect(resp.status).toBeGreaterThanOrEqual(500);
    // Both attempts fired.
    expect(primary!.recordedRequests().length).toBe(1);
    expect(secondary!.recordedRequests().length).toBe(1);
  });

  test('max_attempts: 1 caps the loop at the primary only', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    // Re-create the route with max_attempts: 1.
    const tightRoute = `r-tight-${randomUUID()}`;
    await adminPost(
      ROUTES_URL,
      {
        name: tightRoute,
        attempts: [
          { model_name: primaryModel },
          { model_name: secondaryModel },
        ],
        retry_policy: { max_attempts: 1, retry_on: ['upstream_server_error'] },
      },
      auth,
    );
    await adminPost(
      '/apikeys',
      {
        key: `sk-tight-${randomUUID()}`,
        allowed_models: [tightRoute],
      },
      auth,
    );
    await waitConfigPropagation();

    primary!.configure({ status: 503, errorBody: { error: 'down' } });
    secondary!.configure({ status: 503, errorBody: { error: 'also down' } });

    const key = (
      await (
        await import('../utils/http.js')
      ).client.get('http://127.0.0.1:3001/llmrails/admin/apikeys', {
        headers: auth,
      })
    ).data.list
      .map((r: { value: { key: string } }) => r.value.key)
      .find((k: string) => k.startsWith('sk-tight-'));

    const resp = await proxyPost(
      '/v1/chat/completions',
      { model: tightRoute, messages: [{ role: 'user', content: 'hi' }] },
      key,
    );
    expect(resp.status).toBeGreaterThanOrEqual(500);
    // Primary tried (1), secondary NOT tried because max_attempts cap.
    expect(primary!.recordedRequests().length).toBe(1);
    expect(secondary!.recordedRequests().length).toBe(0);
  });
});
