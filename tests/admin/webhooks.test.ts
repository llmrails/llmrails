import { randomUUID } from 'node:crypto';

import {
  WEBHOOKS_URL,
  adminDelete,
  adminGet,
  adminPost,
  adminPut,
  bearerAuthHeader,
  extractIdFromStorageKey,
  startIsolatedAdminApp,
} from '../utils/admin.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_webhooks';

describe('admin webhooks', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('crud cycle', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const name = `hook-${randomUUID()}`;

    const create = await adminPost(
      WEBHOOKS_URL,
      {
        name,
        url: 'https://example.com/llmrails',
        events: ['audit.write', 'budget.exceeded'],
        secret: 'shared-secret-1234',
      },
      auth,
    );
    expect(create.status).toBe(201);
    const id = extractIdFromStorageKey(create.data.key);

    const get = await adminGet(`${WEBHOOKS_URL}/${id}`, auth);
    expect(get.status).toBe(200);
    expect(get.data.value.events).toContain('audit.write');

    const update = await adminPut(
      `${WEBHOOKS_URL}/${id}`,
      {
        name,
        url: 'https://example.com/llmrails',
        events: ['provider.down'],
        enabled: false,
      },
      auth,
    );
    expect(update.status).toBe(200);
    expect(update.data.value.enabled).toBe(false);

    const del = await adminDelete(`${WEBHOOKS_URL}/${id}`, auth);
    expect(del.status).toBe(200);
  });

  test('rejects unknown event name (schema enum)', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      WEBHOOKS_URL,
      {
        name: `bad-${randomUUID()}`,
        url: 'https://example.com/llmrails',
        events: ['custom.event'],
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects non-http url', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      WEBHOOKS_URL,
      {
        name: `bad-${randomUUID()}`,
        url: 'ftp://example.com/llmrails',
        events: ['audit.write'],
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects too-short secret', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      WEBHOOKS_URL,
      {
        name: `bad-${randomUUID()}`,
        url: 'https://example.com/llmrails',
        events: ['audit.write'],
        secret: 'tiny',
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });
});
