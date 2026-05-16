import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import {
  adminPost,
  bearerAuthHeader,
  startIsolatedAdminApp,
  waitConfigPropagation,
} from '../utils/admin.js';
import { proxyAuthHeader, proxyUrl } from '../utils/proxy.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_files_proxy';
const PROXY_KEY = 'sk-proxy-files-authorized';

const filesUrl = (path = '') => proxyUrl(`/v1/files${path}`);

const postMultipart = async (
  url: string,
  fields: Record<string, string | Blob>,
  apiKey: string,
) => {
  const form = new FormData();
  for (const [k, v] of Object.entries(fields)) {
    form.append(k, v as string | Blob);
  }
  return fetch(url, {
    method: 'POST',
    headers: { ...proxyAuthHeader(apiKey) },
    body: form,
  });
};

describe('proxy /v1/files', () => {
  let server: App | undefined;
  let filesRoot: string | undefined;

  beforeEach(async () => {
    filesRoot = mkdtempSync(join(tmpdir(), 'llmrails-files-test-'));
    server = await startIsolatedAdminApp(ADMIN_KEY, {
      env: { LLMRAILS_FILES_ROOT: filesRoot },
    });
    const auth = bearerAuthHeader(ADMIN_KEY);

    const apiKeyResp = await adminPost(
      '/apikeys',
      { key: PROXY_KEY, allowed_models: [] },
      auth,
    );
    expect(apiKeyResp.status).toBe(201);
    await waitConfigPropagation();
  });

  afterEach(async () => {
    await server?.exit();
    if (filesRoot) {
      try {
        rmSync(filesRoot, { recursive: true, force: true });
      } catch {
        // Best-effort cleanup; OS will reap /tmp later anyway.
      }
    }
  });

  test('upload + get + content + delete round-trip', async () => {
    const content = 'integration-test payload';
    const uploadResp = await postMultipart(
      filesUrl(),
      {
        file: new Blob([content], { type: 'text/plain' }),
        purpose: 'user_data',
      },
      PROXY_KEY,
    );
    expect(uploadResp.status).toBe(200);
    const uploaded = (await uploadResp.json()) as {
      id: string;
      object: string;
      bytes: number;
      filename: string;
      purpose: string;
      status: string;
    };
    // The form's file blob doesn't carry a filename when constructed
    // via `new Blob([...])`, so the gateway falls back to the field
    // name ("file") for the stored filename. We assert the rest of
    // the envelope shape rather than the filename.
    expect(uploaded.id).toMatch(/^file-[0-9a-f]{32}$/);
    expect(uploaded.object).toBe('file');
    expect(uploaded.bytes).toBe(content.length);
    expect(uploaded.purpose).toBe('user_data');
    expect(uploaded.status).toBe('processed');

    // List — exactly the one entry we just uploaded.
    const listResp = await fetch(filesUrl(), {
      headers: proxyAuthHeader(PROXY_KEY),
    });
    expect(listResp.status).toBe(200);
    const list = (await listResp.json()) as {
      object: string;
      data: Array<{ id: string }>;
    };
    expect(list.object).toBe('list');
    expect(list.data.map((f) => f.id)).toContain(uploaded.id);

    // Metadata.
    const metaResp = await fetch(filesUrl(`/${uploaded.id}`), {
      headers: proxyAuthHeader(PROXY_KEY),
    });
    expect(metaResp.status).toBe(200);
    const meta = (await metaResp.json()) as { id: string; bytes: number };
    expect(meta.id).toBe(uploaded.id);
    expect(meta.bytes).toBe(content.length);

    // Content — raw bytes.
    const contentResp = await fetch(filesUrl(`/${uploaded.id}/content`), {
      headers: proxyAuthHeader(PROXY_KEY),
    });
    expect(contentResp.status).toBe(200);
    expect(contentResp.headers.get('content-type')).toBe(
      'application/octet-stream',
    );
    const downloaded = await contentResp.text();
    expect(downloaded).toBe(content);

    // Delete.
    const deleteResp = await fetch(filesUrl(`/${uploaded.id}`), {
      method: 'DELETE',
      headers: proxyAuthHeader(PROXY_KEY),
    });
    expect(deleteResp.status).toBe(200);
    const deleted = (await deleteResp.json()) as {
      id: string;
      deleted: boolean;
    };
    expect(deleted.id).toBe(uploaded.id);
    expect(deleted.deleted).toBe(true);

    // After delete, get → 404.
    const afterResp = await fetch(filesUrl(`/${uploaded.id}`), {
      headers: proxyAuthHeader(PROXY_KEY),
    });
    expect(afterResp.status).toBe(404);
  });

  test('list filters by purpose query param', async () => {
    const a = await postMultipart(
      filesUrl(),
      { file: new Blob(['a'], { type: 'text/plain' }), purpose: 'assistants' },
      PROXY_KEY,
    );
    const b = await postMultipart(
      filesUrl(),
      { file: new Blob(['b'], { type: 'text/plain' }), purpose: 'batch' },
      PROXY_KEY,
    );
    expect(a.status).toBe(200);
    expect(b.status).toBe(200);

    const aId = ((await a.json()) as { id: string }).id;
    const bId = ((await b.json()) as { id: string }).id;

    const listResp = await fetch(`${filesUrl()}?purpose=batch`, {
      headers: proxyAuthHeader(PROXY_KEY),
    });
    expect(listResp.status).toBe(200);
    const list = (await listResp.json()) as { data: Array<{ id: string }> };
    const ids = list.data.map((f) => f.id);
    expect(ids).toContain(bId);
    expect(ids).not.toContain(aId);
  });

  test('upload missing purpose returns 400', async () => {
    const resp = await postMultipart(
      filesUrl(),
      { file: new Blob(['x'], { type: 'text/plain' }) },
      PROXY_KEY,
    );
    expect(resp.status).toBe(400);
    const body = (await resp.json()) as {
      error: { code: string; message: string };
    };
    expect(body.error.code).toBe('missing_field');
    expect(body.error.message).toContain('purpose');
  });

  test('path-traversal file id returns 400', async () => {
    const resp = await fetch(filesUrl('/..%2Fpasswd'), {
      headers: proxyAuthHeader(PROXY_KEY),
    });
    expect(resp.status).toBe(400);
    const body = (await resp.json()) as { error: { code: string } };
    expect(body.error.code).toBe('invalid_file_id');
  });

  test('get unknown id returns 404', async () => {
    const resp = await fetch(
      filesUrl(`/file-${'0'.repeat(32)}`),
      { headers: proxyAuthHeader(PROXY_KEY) },
    );
    expect(resp.status).toBe(404);
    const body = (await resp.json()) as { error: { code: string } };
    expect(body.error.code).toBe('file_not_found');
  });

  test('unauthorized request returns 401', async () => {
    const resp = await fetch(filesUrl(), {
      headers: { Authorization: 'Bearer wrong-key' },
    });
    expect(resp.status).toBe(401);
  });

  test('files_quota_bytes on the api key gates uploads at 413', async () => {
    // Provision a second key with a 50-byte quota. The unrestricted
    // key from beforeEach stays available alongside it so we can
    // confirm the gate is per-key, not global.
    const QUOTA_KEY = 'sk-proxy-files-quota';
    const auth = bearerAuthHeader(ADMIN_KEY);
    const keyResp = await adminPost(
      '/apikeys',
      { key: QUOTA_KEY, allowed_models: [], files_quota_bytes: 50 },
      auth,
    );
    expect(keyResp.status).toBe(201);
    await waitConfigPropagation();

    // 30 bytes — fits.
    const a = await postMultipart(
      filesUrl(),
      {
        file: new Blob(['a'.repeat(30)], { type: 'text/plain' }),
        purpose: 'user_data',
      },
      QUOTA_KEY,
    );
    expect(a.status).toBe(200);
    const aBody = (await a.json()) as { id: string };

    // Another 30 bytes — would push to 60 > 50, rejected.
    const b = await postMultipart(
      filesUrl(),
      {
        file: new Blob(['b'.repeat(30)], { type: 'text/plain' }),
        purpose: 'user_data',
      },
      QUOTA_KEY,
    );
    expect(b.status).toBe(413);
    const bBody = (await b.json()) as {
      error: { code: string; used: number; attempted: number; limit: number };
    };
    expect(bBody.error.code).toBe('files_quota_exceeded');
    expect(bBody.error.used).toBe(30);
    expect(bBody.error.limit).toBe(50);
    expect(bBody.error.attempted).toBe(60);

    // The unrestricted PROXY_KEY can still upload — gate is
    // per-key, not global.
    const c = await postMultipart(
      filesUrl(),
      {
        file: new Blob(['c'.repeat(1000)], { type: 'text/plain' }),
        purpose: 'user_data',
      },
      PROXY_KEY,
    );
    expect(c.status).toBe(200);

    // After deleting the quota-key's existing file, the same 30B
    // upload that just got 413 should now succeed.
    const del = await fetch(filesUrl(`/${aBody.id}`), {
      method: 'DELETE',
      headers: proxyAuthHeader(QUOTA_KEY),
    });
    expect(del.status).toBe(200);

    const retry = await postMultipart(
      filesUrl(),
      {
        file: new Blob(['d'.repeat(30)], { type: 'text/plain' }),
        purpose: 'user_data',
      },
      QUOTA_KEY,
    );
    expect(retry.status).toBe(200);
  });
});
