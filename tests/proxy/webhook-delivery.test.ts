// End-to-end webhook delivery + HMAC signature verification.
//
// Subscribes a webhook sink to llmrails's audit.write event, performs an
// admin write that should trigger it, then verifies the sink received
// the event with a correct sha256 HMAC over the body bytes.

import { createHmac, randomUUID } from 'node:crypto';

import {
  MODELS_URL,
  PROVIDERS_URL,
  WEBHOOKS_URL,
  adminPost,
  adminPut,
  bearerAuthHeader,
  startIsolatedAdminApp,
  waitConfigPropagation,
} from '../utils/admin.js';
import { WebhookSink, startWebhookSink } from '../fixtures/webhook-sink.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_webhook_delivery';

const computeSignature = (secret: string, body: string) =>
  createHmac('sha256', secret).update(body).digest('hex');

describe('proxy webhook delivery', () => {
  let server: App | undefined;
  let sink: WebhookSink | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
    sink = await startWebhookSink();
  });

  afterEach(async () => {
    await sink?.close();
    await server?.exit();
  });

  test('audit.write fires on admin entity creation and arrives signed', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const secret = `webhook-secret-${randomUUID()}`;

    const subResp = await adminPost(
      WEBHOOKS_URL,
      {
        name: `wh-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        url: sink!.url,
        secret,
        events: ['audit.write'],
        enabled: true,
      },
      auth,
    );
    expect(subResp.status).toBe(201);

    await waitConfigPropagation();

    // Trigger an admin write that should produce an audit event.
    const providerId = `wh-prov-${randomUUID()}`;
    const provResp = await adminPut(
      `${PROVIDERS_URL}/${providerId}`,
      {
        name: providerId,
        type: 'openai',
        config: { api_key: 'fake' },
      },
      auth,
    );
    expect(provResp.status).toBe(201);

    const events = await sink!.waitFor((r) => r.length > 0, 5000);
    expect(events.length).toBeGreaterThanOrEqual(1);

    const ev = events[0];
    expect(ev.event).toBe('audit.write');
    expect(ev.signature).toMatch(/^sha256=[0-9a-f]{64}$/);
    const hex = ev.signature!.slice('sha256='.length);
    expect(hex).toBe(computeSignature(secret, ev.bodyText));
  });

  test('webhook NOT subscribed to event receives nothing', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    await adminPost(
      WEBHOOKS_URL,
      {
        name: `wh-no-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        url: sink!.url,
        secret: 'irrelevant',
        events: ['budget.exceeded'], // not audit.write
        enabled: true,
      },
      auth,
    );

    await waitConfigPropagation();
    // Generate an audit.write that this subscriber should NOT receive.
    const providerId = `noop-prov-${randomUUID()}`;
    await adminPut(
      `${PROVIDERS_URL}/${providerId}`,
      { name: providerId, type: 'openai', config: { api_key: 'fake' } },
      auth,
    );
    // Give the dispatcher time to either deliver or not.
    await new Promise((r) => setTimeout(r, 800));
    expect(sink!.events().length).toBe(0);
  });

  test('disabled webhook receives nothing', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    await adminPost(
      WEBHOOKS_URL,
      {
        name: `wh-off-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        url: sink!.url,
        secret: 'irrelevant',
        events: ['audit.write'],
        enabled: false,
      },
      auth,
    );

    await waitConfigPropagation();
    const providerId = `prov-${randomUUID()}`;
    await adminPut(
      `${PROVIDERS_URL}/${providerId}`,
      { name: providerId, type: 'openai', config: { api_key: 'fake' } },
      auth,
    );
    await new Promise((r) => setTimeout(r, 800));
    expect(sink!.events().length).toBe(0);
  });

  test('webhook with no secret omits signature header', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    await adminPost(
      WEBHOOKS_URL,
      {
        name: `wh-unsigned-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        url: sink!.url,
        events: ['audit.write'],
        enabled: true,
      },
      auth,
    );

    await waitConfigPropagation();
    const providerId = `prov-${randomUUID()}`;
    await adminPut(
      `${PROVIDERS_URL}/${providerId}`,
      { name: providerId, type: 'openai', config: { api_key: 'fake' } },
      auth,
    );

    const events = await sink!.waitFor((r) => r.length > 0, 5000);
    expect(events.length).toBeGreaterThanOrEqual(1);
    expect(events[0].signature).toBeUndefined();
  });

  test('webhook receives x-llmrails-webhook with the configured name', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const whName = `wh-named-${randomUUID().replace(/[^a-z0-9]/gi, '')}`;
    await adminPost(
      WEBHOOKS_URL,
      {
        name: whName,
        url: sink!.url,
        secret: `secret-${randomUUID()}`,
        events: ['audit.write'],
        enabled: true,
      },
      auth,
    );

    await waitConfigPropagation();
    const providerId = `wh-named-${randomUUID()}`;
    await adminPut(
      `${PROVIDERS_URL}/${providerId}`,
      { name: providerId, type: 'openai', config: { api_key: 'fake' } },
      auth,
    );

    const events = await sink!.waitFor((r) => r.length > 0, 5000);
    expect(events.length).toBeGreaterThanOrEqual(1);
    // Header carries the SUBSCRIBER's name (only one subscriber here),
    // so every event must match.
    for (const ev of events) {
      expect(ev.name).toBe(whName);
    }
  });
});
