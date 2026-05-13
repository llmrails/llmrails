import { lazy, Suspense, useState } from 'react';
import { Play } from 'lucide-react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from '@/components/ui/sheet';
import { ApiClientError } from '@/lib/api/client';
import { useTestPlugin } from '@/lib/queries/plugins';
import type { PluginTestResponse } from '@/lib/api/types';

const MonacoJsonEditor = lazy(async () => {
  const mod = await import('@/components/ui/monaco-json-editor');
  return { default: mod.MonacoJsonEditor };
});

interface TestDrawerProps {
  pluginId: string | null;
  pluginName?: string;
  onClose: () => void;
}

const DEFAULT_HEADERS = JSON.stringify(
  {
    'x-tenant': 'acme',
    'content-type': 'application/json',
  },
  null,
  2,
);

export function PluginTestDrawer({
  pluginId,
  pluginName,
  onClose,
}: TestDrawerProps) {
  const open = pluginId !== null;
  const test = useTestPlugin();
  const [method, setMethod] = useState('POST');
  const [path, setPath] = useState('/v1/chat/completions');
  const [headersJson, setHeadersJson] = useState(DEFAULT_HEADERS);
  const [apiKeyId, setApiKeyId] = useState('k_test');
  const [result, setResult] = useState<PluginTestResponse | null>(null);
  const [error, setError] = useState<string | null>(null);

  async function handleRun() {
    if (!pluginId) return;
    setResult(null);
    setError(null);
    let headers: Record<string, string>;
    try {
      const parsed = JSON.parse(headersJson);
      if (
        !parsed ||
        typeof parsed !== 'object' ||
        Array.isArray(parsed)
      ) {
        throw new Error('headers must be a JSON object');
      }
      headers = parsed as Record<string, string>;
    } catch (e) {
      setError(`headers JSON: ${(e as Error).message}`);
      return;
    }
    try {
      const r = await test.mutateAsync({
        id: pluginId,
        envelope: {
          method,
          path,
          headers,
          api_key_id: apiKeyId || undefined,
        },
      });
      setResult(r);
    } catch (e) {
      if (e instanceof ApiClientError) {
        setError(e.body.error_msg || `Test failed (${e.status})`);
      } else {
        setError((e as Error).message);
      }
    }
  }

  return (
    <Sheet open={open} onOpenChange={(o) => !o && onClose()}>
      <SheetContent side="right" className="w-[560px] sm:max-w-[560px]">
        <SheetHeader>
          <SheetTitle className="flex items-center gap-2">
            <Play className="h-4 w-4 text-muted-foreground" />
            Test plugin
          </SheetTitle>
          <SheetDescription>
            Runs <span className="font-mono">{pluginName ?? pluginId}</span>{' '}
            against a synthetic envelope. Does not affect production traffic
            or recorded events.
          </SheetDescription>
        </SheetHeader>

        <div className="space-y-4 px-4 py-4">
          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1.5">
              <Label className="text-xs">Method</Label>
              <Input
                value={method}
                onChange={(e) => setMethod(e.target.value)}
              />
            </div>
            <div className="space-y-1.5">
              <Label className="text-xs">Path</Label>
              <Input value={path} onChange={(e) => setPath(e.target.value)} />
            </div>
          </div>
          <div className="space-y-1.5">
            <Label className="text-xs">api_key_id</Label>
            <Input
              value={apiKeyId}
              onChange={(e) => setApiKeyId(e.target.value)}
              placeholder="k_test"
            />
          </div>
          <div className="space-y-1.5">
            <Label className="text-xs">Headers (JSON object)</Label>
            <Suspense
              fallback={
                <div className="h-32 rounded border bg-muted/30 text-xs text-muted-foreground" />
              }
            >
              <MonacoJsonEditor
                height={180}
                value={headersJson}
                onChange={setHeadersJson}
              />
            </Suspense>
          </div>

          <Button onClick={handleRun} disabled={test.isPending}>
            {test.isPending ? 'Running…' : 'Run'}
          </Button>

          {error && (
            <div className="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive">
              {error}
            </div>
          )}

          {result && (
            <div className="space-y-2 rounded-md border bg-card p-3 text-xs">
              <div className="flex items-center gap-2">
                <Badge variant="outline" className="font-mono">
                  {result.outcome}
                </Badge>
                <span className="text-muted-foreground">
                  {result.elapsed_us.toLocaleString()} µs
                </span>
              </div>
              <pre className="overflow-auto rounded bg-muted/40 p-2 font-mono">
                {JSON.stringify(result.decision, null, 2)}
              </pre>
            </div>
          )}
        </div>
      </SheetContent>
    </Sheet>
  );
}
