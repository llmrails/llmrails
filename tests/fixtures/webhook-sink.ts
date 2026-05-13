import { once } from 'node:events';
import { type IncomingHttpHeaders, type Server, createServer } from 'node:http';
import type { AddressInfo, Socket } from 'node:net';

export interface RecordedWebhook {
  event: string;
  signature: string | undefined;
  name: string | undefined;
  bodyText: string;
  bodyJson: unknown;
  headers: IncomingHttpHeaders;
  receivedAt: number;
}

export interface WebhookSinkOptions {
  /** Status code to return; default 200. Set to 500 to force the dispatcher to retry. */
  status?: number;
  /** Optional delay before responding, ms. */
  responseDelayMs?: number;
}

const readBody = async (req: NodeJS.ReadableStream) => {
  const chunks: Buffer[] = [];
  for await (const chunk of req) {
    chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
  }
  return Buffer.concat(chunks).toString('utf8');
};

export class WebhookSink {
  constructor(
    private readonly server: Server,
    private readonly sockets: Set<Socket>,
    private readonly recorded: RecordedWebhook[],
    private readonly state: { options: WebhookSinkOptions },
    readonly url: string,
  ) {}

  configure(options: Partial<WebhookSinkOptions>) {
    this.state.options = { ...this.state.options, ...options };
  }

  events() {
    return [...this.recorded];
  }

  byEvent(event: string) {
    return this.recorded.filter((r) => r.event === event);
  }

  clear() {
    this.recorded.length = 0;
  }

  /** Poll until predicate returns true (or `timeoutMs` elapses). */
  async waitFor(
    predicate: (records: RecordedWebhook[]) => boolean,
    timeoutMs = 5000,
  ): Promise<RecordedWebhook[]> {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (predicate(this.recorded)) return [...this.recorded];
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
    return [...this.recorded];
  }

  async close() {
    for (const socket of this.sockets) {
      socket.destroy();
    }
    this.server.close();
    await once(this.server, 'close');
  }
}

export const startWebhookSink = async (options: WebhookSinkOptions = {}) => {
  const recorded: RecordedWebhook[] = [];
  const sockets = new Set<Socket>();
  const state = { options };

  const server = createServer(async (req, res) => {
    const bodyText = await readBody(req);
    let bodyJson: unknown;
    try {
      bodyJson = JSON.parse(bodyText);
    } catch {
      bodyJson = bodyText;
    }

    const event = String(req.headers['x-llmrails-event'] ?? '');
    const signature = req.headers['x-llmrails-signature'];
    const name = req.headers['x-llmrails-webhook'];

    recorded.push({
      event,
      signature: typeof signature === 'string' ? signature : undefined,
      name: typeof name === 'string' ? name : undefined,
      bodyText,
      bodyJson,
      headers: req.headers,
      receivedAt: Date.now(),
    });

    if (state.options.responseDelayMs) {
      await new Promise((resolve) =>
        setTimeout(resolve, state.options.responseDelayMs),
      );
    }
    res.writeHead(state.options.status ?? 200, {
      'Content-Type': 'application/json',
    });
    res.end(JSON.stringify({ ok: true }));
  });

  server.on('connection', (socket) => {
    sockets.add(socket);
    socket.on('close', () => sockets.delete(socket));
  });

  server.listen(0, '127.0.0.1');
  await once(server, 'listening');

  const address = server.address() as AddressInfo;
  const url = `http://127.0.0.1:${address.port}/llmrails`;

  return new WebhookSink(server, sockets, recorded, state, url);
};
