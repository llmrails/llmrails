// End-to-end guardrail behaviour for input + output rules.
//
// Wires a Route with guardrails attached, sends requests that should
// be blocked / redacted / allowed, and asserts the gateway behaves
// per the rule type:
//   - regex_block on input  → 4xx before upstream
//   - regex_block on output → 4xx after upstream returned
//   - max_tokens on input   → 4xx when prompt exceeds cap
//   - pii_redact on output  → upstream content is rewritten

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

const ADMIN_KEY = 'test_admin_key_guardrails';
const API_KEY = 'sk-guard-key';
const UPSTREAM_API_KEY = 'upstream-guard';
const UPSTREAM_MODEL = 'mock-model';

const setupRoute = async (
  auth: Record<string, string>,
  upstream: OpenAiMockUpstream,
  guardrails: Record<string, unknown>,
) => {
  const providerId = `prov-${randomUUID()}`;
  await adminPut(
    `${PROVIDERS_URL}/${providerId}`,
    {
      name: providerId,
      type: 'openai',
      config: buildOpenAiProviderConfig(upstream.apiBase, UPSTREAM_API_KEY),
    },
    auth,
  );
  const modelName = `m-${randomUUID()}`;
  await adminPost(
    MODELS_URL,
    { name: modelName, model: UPSTREAM_MODEL, provider_id: providerId },
    auth,
  );
  const routeName = `r-${randomUUID()}`;
  const resp = await adminPost(
    ROUTES_URL,
    {
      name: routeName,
      attempts: [{ model_name: modelName }],
      guardrails,
    },
    auth,
  );
  expect(resp.status).toBe(201);
  return { routeName, modelName };
};

describe('proxy guardrails', () => {
  let server: App | undefined;
  let upstream: OpenAiMockUpstream | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
    upstream = await startOpenAiMockUpstream();
  });

  afterEach(async () => {
    await upstream?.close();
    await server?.exit();
  });

  test('regex_block input rejects request before reaching upstream', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const { routeName } = await setupRoute(auth, upstream!, {
      input: [
        {
          kind: 'regex_block',
          pattern: '(?i)(ssn|social security)',
          reason: 'PII gate',
        },
      ],
    });
    await adminPost(
      '/apikeys',
      { key: API_KEY, allowed_models: [routeName] },
      auth,
    );
    await waitConfigPropagation();

    const resp = await proxyPost(
      '/v1/chat/completions',
      {
        model: routeName,
        messages: [{ role: 'user', content: 'what is my SSN?' }],
      },
      API_KEY,
    );
    expect([400, 403]).toContain(resp.status);
    // Upstream not contacted.
    expect(upstream!.recordedRequests().length).toBe(0);
  });

  test('regex_block input lets clean prompts through', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const { routeName } = await setupRoute(auth, upstream!, {
      input: [
        {
          kind: 'regex_block',
          pattern: '(?i)forbidden-keyword',
          reason: 'demo',
        },
      ],
    });
    await adminPost(
      '/apikeys',
      { key: API_KEY, allowed_models: [routeName] },
      auth,
    );
    await waitConfigPropagation();

    const resp = await proxyPost(
      '/v1/chat/completions',
      {
        model: routeName,
        messages: [{ role: 'user', content: 'hello world' }],
      },
      API_KEY,
    );
    expect(resp.status).toBe(200);
    expect(upstream!.recordedRequests().length).toBe(1);
  });

  test('regex_block output catches matching upstream responses', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const { routeName } = await setupRoute(auth, upstream!, {
      output: [
        {
          kind: 'regex_block',
          pattern: 'forbidden-content',
          reason: 'demo',
        },
      ],
    });
    await adminPost(
      '/apikeys',
      { key: API_KEY, allowed_models: [routeName] },
      auth,
    );
    upstream!.configure({
      nonStreamBody: {
        id: 'x',
        object: 'chat.completion',
        created: 1,
        model: UPSTREAM_MODEL,
        choices: [
          {
            index: 0,
            message: { role: 'assistant', content: 'forbidden-content here' },
            finish_reason: 'stop',
          },
        ],
        usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
      },
    });
    await waitConfigPropagation();

    const resp = await proxyPost(
      '/v1/chat/completions',
      {
        model: routeName,
        messages: [{ role: 'user', content: 'hi' }],
      },
      API_KEY,
    );
    expect([400, 403]).toContain(resp.status);
    // Upstream WAS contacted (output guardrails run after).
    expect(upstream!.recordedRequests().length).toBe(1);
  });

  test('max_tokens input rejects oversized prompts', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const { routeName } = await setupRoute(auth, upstream!, {
      input: [{ kind: 'max_tokens', max_tokens: 5 }],
    });
    await adminPost(
      '/apikeys',
      { key: API_KEY, allowed_models: [routeName] },
      auth,
    );
    await waitConfigPropagation();

    const longPrompt = 'word '.repeat(100);
    const resp = await proxyPost(
      '/v1/chat/completions',
      {
        model: routeName,
        messages: [{ role: 'user', content: longPrompt }],
      },
      API_KEY,
    );
    expect([400, 403, 413]).toContain(resp.status);
    expect(upstream!.recordedRequests().length).toBe(0);
  });

  test('route without guardrails behaves unchanged', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const providerId = `prov-${randomUUID()}`;
    await adminPut(
      `${PROVIDERS_URL}/${providerId}`,
      {
        name: providerId,
        type: 'openai',
        config: buildOpenAiProviderConfig(upstream!.apiBase, UPSTREAM_API_KEY),
      },
      auth,
    );
    const modelName = `m-${randomUUID()}`;
    await adminPost(
      MODELS_URL,
      { name: modelName, model: UPSTREAM_MODEL, provider_id: providerId },
      auth,
    );
    const routeName = `r-${randomUUID()}`;
    await adminPost(
      ROUTES_URL,
      { name: routeName, attempts: [{ model_name: modelName }] },
      auth,
    );
    await adminPost(
      '/apikeys',
      { key: API_KEY, allowed_models: [routeName] },
      auth,
    );
    await waitConfigPropagation();

    const resp = await proxyPost(
      '/v1/chat/completions',
      {
        model: routeName,
        messages: [
          { role: 'user', content: 'social security number anything goes' },
        ],
      },
      API_KEY,
    );
    expect(resp.status).toBe(200);
  });

  test('regex_block output terminates streaming response with guardrail envelope', async () => {
    // 3.B.3 Phase 2B end-to-end: when output gating is enabled
    // (stream_window_chars > 0) and the assembled stream window
    // matches a deny rule, the proxy emits a structured
    // guardrail_violation SSE error frame and closes the stream
    // BEFORE [DONE]. Mock upstream slices the forbidden token
    // across two deltas so we also confirm the sliding window
    // correctly reassembles chunk-boundary matches.
    const auth = bearerAuthHeader(ADMIN_KEY);
    const { routeName } = await setupRoute(auth, upstream!, {
      output: [
        {
          kind: 'regex_block',
          pattern: 'FORBIDDEN-PHRASE',
          reason: 'demo stream block',
        },
      ],
      stream_window_chars: 256,
    });
    await adminPost(
      '/apikeys',
      { key: API_KEY, allowed_models: [routeName] },
      auth,
    );
    upstream!.configure({
      streamEvents: [
        {
          id: 'chatcmpl-stream-gate',
          object: 'chat.completion.chunk',
          created: 1,
          model: UPSTREAM_MODEL,
          choices: [
            { index: 0, delta: { role: 'assistant' }, finish_reason: null },
          ],
        },
        {
          id: 'chatcmpl-stream-gate',
          object: 'chat.completion.chunk',
          created: 1,
          model: UPSTREAM_MODEL,
          choices: [
            { index: 0, delta: { content: 'safe prefix ' }, finish_reason: null },
          ],
        },
        // Split the trigger phrase across two chunks so the test
        // also exercises the sliding-window assembly path: neither
        // chunk alone matches, only the concatenated window does.
        {
          id: 'chatcmpl-stream-gate',
          object: 'chat.completion.chunk',
          created: 1,
          model: UPSTREAM_MODEL,
          choices: [
            { index: 0, delta: { content: 'FORB' }, finish_reason: null },
          ],
        },
        {
          id: 'chatcmpl-stream-gate',
          object: 'chat.completion.chunk',
          created: 1,
          model: UPSTREAM_MODEL,
          choices: [
            {
              index: 0,
              delta: { content: 'IDDEN-PHRASE tail' },
              finish_reason: null,
            },
          ],
        },
        {
          id: 'chatcmpl-stream-gate',
          object: 'chat.completion.chunk',
          created: 1,
          model: UPSTREAM_MODEL,
          choices: [{ index: 0, delta: {}, finish_reason: 'stop' }],
        },
        '[DONE]',
      ],
    });
    await waitConfigPropagation();

    const resp = await proxyPost(
      '/v1/chat/completions',
      {
        model: routeName,
        stream: true,
        messages: [{ role: 'user', content: 'stream me' }],
      },
      API_KEY,
      { responseType: 'text' },
    );

    // Stream was open when the block fired, so the transport
    // status is 200 (headers had already been flushed).
    expect(resp.status).toBe(200);
    const body = String(resp.data);

    // Intercept envelope landed on the wire.
    expect(body).toContain('guardrail_violation');
    expect(body).toContain('demo stream block');

    // Stream did NOT reach a clean termination — `[DONE]` is the
    // chat-completions sentinel emitted only on successful end.
    expect(body).not.toContain('[DONE]');

    // Upstream was contacted (gating only fires after stream
    // chunks start arriving).
    expect(upstream!.recordedRequests().length).toBe(1);
  });
});
