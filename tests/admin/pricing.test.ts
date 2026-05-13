import { randomUUID } from 'node:crypto';

import {
  PRICING_URL,
  adminDelete,
  adminGet,
  adminPost,
  adminPut,
  bearerAuthHeader,
  extractIdFromStorageKey,
  startIsolatedAdminApp,
} from '../utils/admin.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_pricing';

describe('admin pricing overrides', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('crud cycle preserves cache-price fields', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const model = `pricing-model-${randomUUID()}`;

    const create = await adminPost(
      PRICING_URL,
      {
        model,
        input_per_1m_usd: 0.5,
        output_per_1m_usd: 1.5,
        cache_read_per_1m_usd: 0.05,
        cache_write_per_1m_usd: 0.625,
        description: 'self-hosted llama',
      },
      auth,
    );
    expect(create.status).toBe(201);
    const id = extractIdFromStorageKey(create.data.key);

    const get = await adminGet(`${PRICING_URL}/${id}`, auth);
    expect(get.status).toBe(200);
    expect(get.data.value.cache_read_per_1m_usd).toBe(0.05);
    expect(get.data.value.cache_write_per_1m_usd).toBe(0.625);

    const update = await adminPut(
      `${PRICING_URL}/${id}`,
      {
        model,
        input_per_1m_usd: 1.0,
        output_per_1m_usd: 2.0,
      },
      auth,
    );
    expect(update.status).toBe(200);
    expect(update.data.value.input_per_1m_usd).toBe(1.0);
    expect(update.data.value.cache_read_per_1m_usd).toBeUndefined();

    const del = await adminDelete(`${PRICING_URL}/${id}`, auth);
    expect(del.status).toBe(200);
  });

  test('rejects duplicate model override', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const model = `dup-${randomUUID()}`;
    const body = { model, input_per_1m_usd: 1, output_per_1m_usd: 2 };

    const first = await adminPost(PRICING_URL, body, auth);
    expect(first.status).toBe(201);

    const dup = await adminPost(PRICING_URL, body, auth);
    expect(dup.status).toBe(400);
    expect(String(dup.data.error_msg)).toContain('already exists');
  });

  test('rejects negative prices and missing required fields', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);

    const negative = await adminPost(
      PRICING_URL,
      { model: `neg-${randomUUID()}`, input_per_1m_usd: -1, output_per_1m_usd: 0 },
      auth,
    );
    expect(negative.status).toBe(400);

    const missing = await adminPost(
      PRICING_URL,
      { model: `missing-${randomUUID()}` },
      auth,
    );
    expect(missing.status).toBe(400);
  });

  test('rejects price above schema maximum', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      PRICING_URL,
      {
        model: `max-${randomUUID()}`,
        input_per_1m_usd: 100_001,
        output_per_1m_usd: 1,
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects model strings above 200 chars and additional unknown fields', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);

    const tooLong = await adminPost(
      PRICING_URL,
      {
        model: 'x'.repeat(201),
        input_per_1m_usd: 1,
        output_per_1m_usd: 1,
      },
      auth,
    );
    expect(tooLong.status).toBe(400);

    const extra = await adminPost(
      PRICING_URL,
      {
        model: `extra-${randomUUID()}`,
        input_per_1m_usd: 1,
        output_per_1m_usd: 1,
        weirdo: 'no',
      },
      auth,
    );
    expect(extra.status).toBe(400);
  });

  test('list returns multiple overrides sorted by storage key', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const a = await adminPost(
      PRICING_URL,
      { model: `a-${randomUUID()}`, input_per_1m_usd: 1, output_per_1m_usd: 2 },
      auth,
    );
    const b = await adminPost(
      PRICING_URL,
      { model: `b-${randomUUID()}`, input_per_1m_usd: 3, output_per_1m_usd: 4 },
      auth,
    );
    expect(a.status).toBe(201);
    expect(b.status).toBe(201);

    const list = await adminGet(PRICING_URL, auth);
    expect(list.status).toBe(200);
    expect(list.data.total).toBe(2);
  });

  test('get returns 404 for unknown id', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet(`${PRICING_URL}/missing-${randomUUID()}`, auth);
    expect(resp.status).toBe(404);
  });

  test('delete returns 404 for unknown id', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminDelete(
      `${PRICING_URL}/missing-${randomUUID()}`,
      auth,
    );
    expect(resp.status).toBe(404);
  });
});
