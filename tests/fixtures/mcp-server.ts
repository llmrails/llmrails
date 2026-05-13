import { once } from 'node:events';
import {
  type IncomingHttpHeaders,
  type Server,
  createServer,
} from 'node:http';
import type { AddressInfo, Socket } from 'node:net';

/** One JSON-RPC frame the mock server saw. */
export interface RecordedMcpRequest {
  method: string;
  params: unknown;
  id: number | string | undefined;
  headers: IncomingHttpHeaders;
  sessionId: string | undefined;
}

/** Shape of a tool the mock server advertises through `tools/list`. */
export interface MockMcpTool {
  name: string;
  description?: string;
  inputSchema?: Record<string, unknown>;
}

export interface MockMcpServerOptions {
  tools?: MockMcpTool[];
  /** Force `initialize` to respond with this HTTP status. */
  initializeStatus?: number;
  /** Replace the tools/call result body. */
  toolCallResult?: { content: unknown; is_error?: boolean };
  /** Custom session id; default = `mock-${random}`. */
  sessionId?: string;
}

const DEFAULT_TOOLS: MockMcpTool[] = [
  {
    name: 'echo',
    description: 'Echoes back whatever you send.',
    inputSchema: {
      type: 'object',
      properties: { text: { type: 'string' } },
      required: ['text'],
    },
  },
];

const readBody = async (req: NodeJS.ReadableStream) => {
  const chunks: Buffer[] = [];
  for await (const chunk of req) {
    chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
  }
  return Buffer.concat(chunks).toString('utf8');
};

export class MockMcpServer {
  constructor(
    private readonly server: Server,
    private readonly sockets: Set<Socket>,
    private readonly recorded: RecordedMcpRequest[],
    private readonly state: { options: MockMcpServerOptions },
    readonly url: string,
  ) {}

  configure(options: Partial<MockMcpServerOptions>) {
    this.state.options = { ...this.state.options, ...options };
  }

  requests() {
    return [...this.recorded];
  }

  byMethod(method: string) {
    return this.recorded.filter((r) => r.method === method);
  }

  clear() {
    this.recorded.length = 0;
  }

  async close() {
    for (const s of this.sockets) s.destroy();
    this.server.close();
    await once(this.server, 'close');
  }
}

export const startMockMcpServer = async (
  options: MockMcpServerOptions = {},
) => {
  const recorded: RecordedMcpRequest[] = [];
  const sockets = new Set<Socket>();
  const sessionId =
    options.sessionId ?? `mock-${Math.random().toString(36).slice(2)}`;
  const state = { options: { ...options, sessionId } };

  const server = createServer(async (req, res) => {
    if (req.method !== 'POST') {
      res.writeHead(405).end();
      return;
    }
    const bodyText = await readBody(req);
    let parsed: {
      jsonrpc?: string;
      id?: number | string;
      method?: string;
      params?: unknown;
    };
    try {
      parsed = JSON.parse(bodyText);
    } catch {
      res
        .writeHead(400, { 'Content-Type': 'application/json' })
        .end(JSON.stringify({ jsonrpc: '2.0', id: null, error: { code: -32700, message: 'parse error' } }));
      return;
    }

    recorded.push({
      method: parsed.method ?? '',
      params: parsed.params,
      id: parsed.id,
      headers: req.headers,
      sessionId:
        typeof req.headers['mcp-session-id'] === 'string'
          ? req.headers['mcp-session-id']
          : undefined,
    });

    // Notifications (no id) — ack with 202, no body.
    if (parsed.id === undefined) {
      res.writeHead(202).end();
      return;
    }

    const opts = state.options;
    let result: unknown;
    switch (parsed.method) {
      case 'initialize': {
        if (opts.initializeStatus && opts.initializeStatus >= 400) {
          res
            .writeHead(opts.initializeStatus, {
              'Content-Type': 'application/json',
            })
            .end(JSON.stringify({ error: 'mock-initialize-error' }));
          return;
        }
        result = {
          protocolVersion: '2025-03-26',
          capabilities: { tools: { listChanged: false } },
          serverInfo: { name: 'mock-mcp', version: '0.0.1' },
        };
        break;
      }
      case 'tools/list': {
        result = { tools: opts.tools ?? DEFAULT_TOOLS };
        break;
      }
      case 'tools/call': {
        const params = parsed.params as {
          name: string;
          arguments?: Record<string, unknown>;
        };
        if (opts.toolCallResult !== undefined) {
          result = {
            content: opts.toolCallResult.content,
            isError: Boolean(opts.toolCallResult.is_error),
          };
        } else {
          result = {
            content: [
              {
                type: 'text',
                text: `tool ${params.name} ran with ${JSON.stringify(
                  params.arguments ?? {},
                )}`,
              },
            ],
            isError: false,
          };
        }
        break;
      }
      default:
        res
          .writeHead(200, {
            'Content-Type': 'application/json',
            'Mcp-Session-Id': sessionId,
          })
          .end(
            JSON.stringify({
              jsonrpc: '2.0',
              id: parsed.id,
              error: { code: -32601, message: `method ${parsed.method} not found` },
            }),
          );
        return;
    }

    res
      .writeHead(200, {
        'Content-Type': 'application/json',
        'Mcp-Session-Id': sessionId,
      })
      .end(JSON.stringify({ jsonrpc: '2.0', id: parsed.id, result }));
  });

  server.on('connection', (s) => {
    sockets.add(s);
    s.on('close', () => sockets.delete(s));
  });

  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const { port } = server.address() as AddressInfo;
  const url = `http://127.0.0.1:${port}/mcp`;

  return new MockMcpServer(server, sockets, recorded, state, url);
};
