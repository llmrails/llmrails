import { randomUUID } from 'node:crypto';

import {
  MODELS_URL,
  PROVIDERS_URL,
  adminPost,
  adminPut,
  bearerAuthHeader,
  startIsolatedAdminApp,
  waitConfigPropagation,
} from '../utils/admin.js';
import {
  OpenAiMockUpstream,
  buildOpenAiProviderConfig,
  buildOpenAiProviderModel,
  startOpenAiMockUpstream,
} from '../utils/mock-upstream.js';
import { proxyAuthHeader, proxyPost, proxyUrl } from '../utils/proxy.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_images_proxy';
const PROXY_KEY = 'sk-proxy-images-authorized';
const UPSTREAM_API_KEY = 'upstream-key-images';

describe('proxy /v1/images', () => {
  let server: App | undefined;
  let upstream: OpenAiMockUpstream | undefined;
  let modelName = '';

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
    upstream = await startOpenAiMockUpstream();
    const auth = bearerAuthHeader(ADMIN_KEY);

    modelName = `image-${randomUUID()}`;
    const providerId = `image-provider-${randomUUID()}`;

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

    const modelResp = await adminPost(
      MODELS_URL,
      {
        name: modelName,
        model: buildOpenAiProviderModel(modelName),
        provider_id: providerId,
      },
      auth,
    );
    expect(modelResp.status).toBe(201);

    const keyResp = await adminPost(
      '/apikeys',
      { key: PROXY_KEY, allowed_models: [modelName] },
      auth,
    );
    expect(keyResp.status).toBe(201);

    await waitConfigPropagation();
  });

  afterEach(async () => {
    await upstream?.close();
    await server?.exit();
  });

  test('image generation forwards to upstream and returns envelope', async () => {
    upstream?.configure({
      images: {
        body: {
          created: 42,
          data: [
            {
              url: 'https://example.invalid/i.png',
              revised_prompt: 'a friendly otter',
            },
          ],
        },
      },
    });

    const resp = await proxyPost(
      '/v1/images/generations',
      {
        model: modelName,
        prompt: 'an otter',
        n: 1,
        size: '1024x1024',
      },
      PROXY_KEY,
    );

    expect(resp.status).toBe(200);
    expect(resp.data.created).toBe(42);
    expect(resp.data.data[0].url).toBe('https://example.invalid/i.png');
    expect(resp.data.data[0].revised_prompt).toBe('a friendly otter');

    const recorded = upstream?.takeRecordedRequests() ?? [];
    expect(recorded).toHaveLength(1);
    expect(recorded[0]?.url).toBe('/v1/images/generations');
    expect(recorded[0]?.headers.authorization).toBe(
      `Bearer ${UPSTREAM_API_KEY}`,
    );
    expect((recorded[0]?.bodyJson as { prompt: string }).prompt).toBe(
      'an otter',
    );
  });

  test('image edits multipart in → JSON out', async () => {
    upstream?.configure({
      images: { body: { created: 1, data: [{ b64_json: 'mock-b64' }] } },
    });

    const form = new FormData();
    form.append('model', modelName);
    form.append('prompt', 'add a hat');
    form.append(
      'image',
      new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], {
        type: 'image/png',
      }),
      'cat.png',
    );

    const resp = await fetch(proxyUrl('/v1/images/edits'), {
      method: 'POST',
      headers: proxyAuthHeader(PROXY_KEY),
      body: form,
    });
    expect(resp.status).toBe(200);
    const body = (await resp.json()) as {
      data: Array<{ b64_json: string }>;
    };
    expect(body.data[0].b64_json).toBe('mock-b64');

    const recorded = upstream?.takeRecordedRequests() ?? [];
    expect(recorded).toHaveLength(1);
    expect(recorded[0]?.url).toBe('/v1/images/edits');
    // Body is multipart at the upstream — we just confirm the boundary
    // landed and the prompt is encoded somewhere in it.
    expect(recorded[0]?.headers['content-type']).toContain(
      'multipart/form-data',
    );
    expect(recorded[0]?.bodyText).toContain('add a hat');
  });

  test('image variations multipart in → JSON out', async () => {
    upstream?.configure({
      images: {
        body: { created: 1, data: [{ url: 'https://example.invalid/v.png' }] },
      },
    });

    const form = new FormData();
    form.append('model', modelName);
    form.append(
      'image',
      new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], {
        type: 'image/png',
      }),
      'src.png',
    );

    const resp = await fetch(proxyUrl('/v1/images/variations'), {
      method: 'POST',
      headers: proxyAuthHeader(PROXY_KEY),
      body: form,
    });
    expect(resp.status).toBe(200);
    const body = (await resp.json()) as {
      data: Array<{ url: string }>;
    };
    expect(body.data[0].url).toBe('https://example.invalid/v.png');

    const recorded = upstream?.takeRecordedRequests() ?? [];
    expect(recorded).toHaveLength(1);
    expect(recorded[0]?.url).toBe('/v1/images/variations');
  });

  test('upstream 500 maps to 502 provider_error', async () => {
    upstream?.configure({
      images: {
        status: 500,
        errorBody: {
          error: { message: 'mock images failure', type: 'server_error' },
        },
      },
    });

    const resp = await proxyPost(
      '/v1/images/generations',
      { model: modelName, prompt: 'will fail' },
      PROXY_KEY,
    );
    expect(resp.status).toBe(502);
    expect(resp.data.error.code).toBe('provider_error');
  });
});
