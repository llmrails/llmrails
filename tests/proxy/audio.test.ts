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
  buildOpenAiProviderModel,
  startOpenAiMockUpstream,
} from '../utils/mock-upstream.js';
import { proxyAuthHeader, proxyPost, proxyUrl } from '../utils/proxy.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_audio_proxy';
const PROXY_KEY = 'sk-proxy-audio-authorized';
const UPSTREAM_API_KEY = 'upstream-key-audio';

describe('proxy /v1/audio', () => {
  let server: App | undefined;
  let upstream: OpenAiMockUpstream | undefined;
  let modelName = '';

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
    upstream = await startOpenAiMockUpstream();
    const auth = bearerAuthHeader(ADMIN_KEY);

    modelName = `audio-${randomUUID()}`;
    const providerId = `audio-provider-${randomUUID()}`;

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

  test('transcription multipart in → JSON out', async () => {
    upstream?.configure({
      audioTranscription: { body: { text: 'hello world', language: 'en' } },
    });

    const form = new FormData();
    form.append('model', modelName);
    form.append(
      'file',
      new Blob([new Uint8Array([0xff, 0xfb])], { type: 'audio/mpeg' }),
      'clip.mp3',
    );

    const resp = await fetch(proxyUrl('/v1/audio/transcriptions'), {
      method: 'POST',
      headers: proxyAuthHeader(PROXY_KEY),
      body: form,
    });
    expect(resp.status).toBe(200);
    const body = (await resp.json()) as { text: string; language: string };
    expect(body.text).toBe('hello world');
    expect(body.language).toBe('en');

    const recorded = upstream?.takeRecordedRequests() ?? [];
    expect(recorded).toHaveLength(1);
    expect(recorded[0]?.url).toBe('/v1/audio/transcriptions');
    expect(recorded[0]?.headers['content-type']).toContain(
      'multipart/form-data',
    );
    expect(recorded[0]?.headers.authorization).toBe(
      `Bearer ${UPSTREAM_API_KEY}`,
    );
  });

  test('translation hits the translations path on upstream', async () => {
    upstream?.configure({
      audioTranscription: { body: { text: 'translated text' } },
    });

    const form = new FormData();
    form.append('model', modelName);
    form.append(
      'file',
      new Blob([new Uint8Array([0xff, 0xfb])], { type: 'audio/mpeg' }),
      'clip.mp3',
    );

    const resp = await fetch(proxyUrl('/v1/audio/translations'), {
      method: 'POST',
      headers: proxyAuthHeader(PROXY_KEY),
      body: form,
    });
    expect(resp.status).toBe(200);
    const body = (await resp.json()) as { text: string };
    expect(body.text).toBe('translated text');

    const recorded = upstream?.takeRecordedRequests() ?? [];
    expect(recorded).toHaveLength(1);
    expect(recorded[0]?.url).toBe('/v1/audio/translations');
  });

  test('speech JSON in → binary audio out, Content-Type propagated', async () => {
    const audioBytes = Buffer.from([0x4f, 0x67, 0x67, 0x53]); // "OggS" header
    upstream?.configure({
      audioSpeech: { bytes: audioBytes, contentType: 'audio/ogg' },
    });

    const resp = await proxyPost(
      '/v1/audio/speech',
      {
        model: modelName,
        input: 'hello',
        voice: 'alloy',
        response_format: 'opus',
      },
      PROXY_KEY,
      { responseType: 'arraybuffer' },
    );
    expect(resp.status).toBe(200);
    expect(resp.headers['content-type']).toBe('audio/ogg');
    const downloaded = Buffer.from(resp.data as ArrayBuffer);
    expect(downloaded.equals(audioBytes)).toBe(true);

    const recorded = upstream?.takeRecordedRequests() ?? [];
    expect(recorded).toHaveLength(1);
    expect(recorded[0]?.url).toBe('/v1/audio/speech');
  });

  test('transcription missing model field → 400', async () => {
    const form = new FormData();
    form.append(
      'file',
      new Blob([new Uint8Array([0xff, 0xfb])], { type: 'audio/mpeg' }),
      'clip.mp3',
    );

    const resp = await fetch(proxyUrl('/v1/audio/transcriptions'), {
      method: 'POST',
      headers: proxyAuthHeader(PROXY_KEY),
      body: form,
    });
    expect(resp.status).toBe(400);
    const body = (await resp.json()) as {
      error: { code: string; message: string };
    };
    expect(body.error.code).toBe('missing_field');
    expect(body.error.message).toContain('model');
  });

  test('upstream 500 on transcription → 502 provider_error', async () => {
    upstream?.configure({
      audioTranscription: {
        status: 500,
        errorBody: { error: { message: 'whisper-broke', type: 'server_error' } },
      },
    });

    const form = new FormData();
    form.append('model', modelName);
    form.append(
      'file',
      new Blob([new Uint8Array([0xff, 0xfb])], { type: 'audio/mpeg' }),
      'clip.mp3',
    );

    const resp = await fetch(proxyUrl('/v1/audio/transcriptions'), {
      method: 'POST',
      headers: proxyAuthHeader(PROXY_KEY),
      body: form,
    });
    expect(resp.status).toBe(502);
    const body = (await resp.json()) as { error: { code: string } };
    expect(body.error.code).toBe('provider_error');
  });

  test('speech response cache: repeat request hits cache, not upstream', async () => {
    // Wire a route over the same model with cache enabled so the
    // handler picks up route.cache.{enabled, ttl_seconds}. The
    // identifier the proxy resolves is the route name.
    const auth = bearerAuthHeader(ADMIN_KEY);
    const routeName = `speech-cached-route-${Date.now()}`;
    const routeResp = await adminPost(
      ROUTES_URL,
      {
        name: routeName,
        attempts: [{ model_name: modelName }],
        cache: { enabled: true, ttl_seconds: 60, ignore_fields: [] },
      },
      auth,
    );
    expect(routeResp.status).toBe(201);

    // Grant the proxy key access to the route name (used as the
    // identifier on resolve_attempts).
    const cachedKey = `${PROXY_KEY}-cached`;
    const keyResp = await adminPost(
      '/apikeys',
      { key: cachedKey, allowed_models: [routeName] },
      auth,
    );
    expect(keyResp.status).toBe(201);
    await waitConfigPropagation();

    const audioBytes = Buffer.from([0x4f, 0x67, 0x67, 0x53, 0x10, 0x20]);
    upstream?.configure({
      audioSpeech: { bytes: audioBytes, contentType: 'audio/ogg' },
    });
    upstream?.takeRecordedRequests();

    const requestBody = {
      model: routeName,
      input: 'cache-this-prompt',
      voice: 'alloy',
      response_format: 'opus',
    };

    // First call — cache miss, upstream is hit.
    const first = await proxyPost('/v1/audio/speech', requestBody, cachedKey, {
      responseType: 'arraybuffer',
    });
    expect(first.status).toBe(200);
    expect(first.headers['content-type']).toBe('audio/ogg');
    expect(Buffer.from(first.data as ArrayBuffer).equals(audioBytes)).toBe(true);

    const recordedAfterFirst = upstream?.takeRecordedRequests() ?? [];
    expect(recordedAfterFirst).toHaveLength(1);

    // Second identical call — should be served from cache. Upstream
    // sees zero new requests.
    const second = await proxyPost(
      '/v1/audio/speech',
      requestBody,
      cachedKey,
      { responseType: 'arraybuffer' },
    );
    expect(second.status).toBe(200);
    expect(second.headers['content-type']).toBe('audio/ogg');
    expect(second.headers['x-llmrails-cache']).toBe('hit');
    expect(Buffer.from(second.data as ArrayBuffer).equals(audioBytes)).toBe(true);

    const recordedAfterSecond = upstream?.takeRecordedRequests() ?? [];
    expect(recordedAfterSecond).toHaveLength(0);

    // Sanity: a *different* input lands a fresh upstream call.
    const third = await proxyPost(
      '/v1/audio/speech',
      { ...requestBody, input: 'different-prompt' },
      cachedKey,
      { responseType: 'arraybuffer' },
    );
    expect(third.status).toBe(200);
    expect(third.headers['x-llmrails-cache']).toBeUndefined();
    const recordedAfterThird = upstream?.takeRecordedRequests() ?? [];
    expect(recordedAfterThird).toHaveLength(1);
  });
});
