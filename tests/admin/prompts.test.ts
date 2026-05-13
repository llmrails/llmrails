import { randomUUID } from 'node:crypto';

import {
  PROMPTS_URL,
  adminDelete,
  adminGet,
  adminPost,
  adminPut,
  bearerAuthHeader,
  extractIdFromStorageKey,
  startIsolatedAdminApp,
} from '../utils/admin.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_prompts';

describe('admin prompts', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('full crud cycle with variables and tags', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const name = `prompt-${randomUUID().replace(/[^a-z0-9]/gi, '')}`;

    const create = await adminPost(
      PROMPTS_URL,
      {
        name,
        body: 'Translate {{text}} to {{lang}}',
        description: 'i18n helper',
        tags: ['translate', 'i18n'],
        variables: [
          { name: 'text', required: true },
          { name: 'lang', default: 'en' },
        ],
      },
      auth,
    );
    expect(create.status).toBe(201);
    const id = extractIdFromStorageKey(create.data.key);

    const list = await adminGet(PROMPTS_URL, auth);
    expect(list.data.total).toBe(1);

    const get = await adminGet(`${PROMPTS_URL}/${id}`, auth);
    expect(get.data.value.variables).toHaveLength(2);
    expect(get.data.value.tags).toContain('translate');

    const update = await adminPut(
      `${PROMPTS_URL}/${id}`,
      {
        name,
        body: 'Translate {{text}} to {{lang}}.\nKeep it concise.',
        tags: ['translate'],
        variables: [{ name: 'text', required: true }],
      },
      auth,
    );
    expect(update.status).toBe(200);
    expect(update.data.value.variables).toHaveLength(1);

    const del = await adminDelete(`${PROMPTS_URL}/${id}`, auth);
    expect(del.status).toBe(200);
  });

  test('rejects duplicate prompt name', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const name = `dup-${randomUUID().replace(/[^a-z0-9]/gi, '')}`;
    const body = { name, body: 'hi' };

    const first = await adminPost(PROMPTS_URL, body, auth);
    expect(first.status).toBe(201);

    const dup = await adminPost(PROMPTS_URL, body, auth);
    expect(dup.status).toBe(400);
    expect(String(dup.data.error_msg)).toContain('already exists');
  });

  test('rejects empty body', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      PROMPTS_URL,
      { name: `empty-${randomUUID().replace(/[^a-z0-9]/gi, '')}`, body: '' },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects invalid variable name', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      PROMPTS_URL,
      {
        name: `bad-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        body: 'hi',
        variables: [{ name: '1-not-an-ident' }],
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects name with illegal characters (must match [a-zA-Z0-9_.\\-])', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      PROMPTS_URL,
      { name: 'spaces are bad', body: 'ok' },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects body above the 65 536 byte maximum', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      PROMPTS_URL,
      {
        name: `large-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        body: 'x'.repeat(65_537),
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('accepts body at the exact maximum length', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      PROMPTS_URL,
      {
        name: `edge-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        body: 'x'.repeat(65_536),
      },
      auth,
    );
    expect(resp.status).toBe(201);
  });

  test('rejects more than 32 tags', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      PROMPTS_URL,
      {
        name: `tags-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        body: 'hi',
        tags: Array.from({ length: 33 }, (_, i) => `t${i}`),
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects more than 64 variables', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      PROMPTS_URL,
      {
        name: `vars-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        body: 'hi',
        variables: Array.from({ length: 65 }, (_, i) => ({ name: `v${i}` })),
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('round-trips full payload preserving descriptions', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const name = `rich-${randomUUID().replace(/[^a-z0-9]/gi, '')}`;
    const resp = await adminPost(
      PROMPTS_URL,
      {
        name,
        body: 'Hello {{name}}',
        description: 'a friendly greeting',
        tags: ['greeting', 'demo'],
        variables: [
          {
            name: 'name',
            description: 'recipient',
            required: true,
            default: 'world',
          },
        ],
      },
      auth,
    );
    expect(resp.status).toBe(201);
    expect(resp.data.value.description).toBe('a friendly greeting');
    expect(resp.data.value.variables[0].description).toBe('recipient');
    expect(resp.data.value.variables[0].default).toBe('world');
  });
});
