import { lazy, Suspense, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { ApiClientError } from '@/lib/api/client';
import { useCreatePlugin, useUploadPlugin } from '@/lib/queries/plugins';
import type { Plugin } from '@/lib/api/types';

const MonacoJsonEditor = lazy(async () => {
  const mod = await import('@/components/ui/monaco-json-editor');
  return { default: mod.MonacoJsonEditor };
});

interface CreateDialogProps {
  open: boolean;
  onClose: () => void;
}

type SourceKind = 'bytes' | 'url';

const PLACEHOLDER_BYTES = 'AGFzbQEAAAA='; // empty WASM magic header; gets replaced via upload

export function PluginCreateDialog({ open, onClose }: CreateDialogProps) {
  const create = useCreatePlugin();
  const upload = useUploadPlugin();
  const [name, setName] = useState('');
  const [sourceKind, setSourceKind] = useState<SourceKind>('bytes');
  const [file, setFile] = useState<File | null>(null);
  const [url, setUrl] = useState('');
  const [sha256, setSha256] = useState('');
  const [timeoutMs, setTimeoutMs] = useState('50');
  const [failOpen, setFailOpen] = useState(true);
  const [configJson, setConfigJson] = useState('{}');
  const [error, setError] = useState<string | null>(null);

  function reset() {
    setName('');
    setSourceKind('bytes');
    setFile(null);
    setUrl('');
    setSha256('');
    setTimeoutMs('50');
    setFailOpen(true);
    setConfigJson('{}');
    setError(null);
  }

  function handleClose() {
    reset();
    onClose();
  }

  async function handleSubmit() {
    setError(null);
    const trimmedName = name.trim();
    if (!/^[a-zA-Z0-9_.-]+$/.test(trimmedName)) {
      setError(
        'Name must match [a-zA-Z0-9_.-]+ — that is what the admin schema enforces.',
      );
      return;
    }
    let parsedConfig: Record<string, unknown>;
    try {
      const parsed = JSON.parse(configJson);
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
        throw new Error('config must be a JSON object');
      }
      parsedConfig = parsed as Record<string, unknown>;
    } catch (e) {
      setError(`config JSON: ${(e as Error).message}`);
      return;
    }
    const timeout = Number.parseInt(timeoutMs, 10);
    if (!Number.isFinite(timeout) || timeout < 1 || timeout > 5000) {
      setError('timeout_ms must be between 1 and 5000.');
      return;
    }

    let plugin: Plugin;
    if (sourceKind === 'url') {
      if (!/^https?:\/\//.test(url.trim())) {
        setError('URL must start with http:// or https://');
        return;
      }
      plugin = {
        name: trimmedName,
        kind: 'wasm',
        source: {
          type: 'url',
          url: url.trim(),
          ...(sha256.trim()
            ? { sha256: sha256.trim().toLowerCase() }
            : {}),
        },
        hooks: ['on_request_received'],
        enabled: false,
        config: parsedConfig,
        timeout_ms: timeout,
        fail_open: failOpen,
      };
    } else {
      plugin = {
        name: trimmedName,
        kind: 'wasm',
        source: { type: 'bytes', bytes_base64: PLACEHOLDER_BYTES },
        hooks: ['on_request_received'],
        enabled: false,
        config: parsedConfig,
        timeout_ms: timeout,
        fail_open: failOpen,
      };
    }

    try {
      const created = await create.mutateAsync(plugin);
      const id = created.key.replace(/^\/plugins\//, '');
      if (sourceKind === 'bytes' && file) {
        await upload.mutateAsync({ id, file });
      }
      handleClose();
    } catch (e) {
      if (e instanceof ApiClientError) {
        setError(e.body.error_msg || `Create failed (${e.status})`);
      } else {
        setError((e as Error).message);
      }
    }
  }

  return (
    <Dialog open={open} onOpenChange={(o) => !o && handleClose()}>
      <DialogContent className="max-w-lg">
        <DialogHeader>
          <DialogTitle>Add plugin</DialogTitle>
          <DialogDescription>
            New plugins start disabled. Toggle them on from the list once
            you've verified the upload.
          </DialogDescription>
        </DialogHeader>

        <div className="space-y-4 py-2">
          <div className="space-y-1.5">
            <Label className="text-xs">Name</Label>
            <Input
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="my-tenant-blocklist"
            />
          </div>

          <div className="space-y-1.5">
            <Label className="text-xs">Source</Label>
            <div className="flex gap-2">
              <Button
                type="button"
                size="sm"
                variant={sourceKind === 'bytes' ? 'default' : 'outline'}
                onClick={() => setSourceKind('bytes')}
              >
                Upload bytes
              </Button>
              <Button
                type="button"
                size="sm"
                variant={sourceKind === 'url' ? 'default' : 'outline'}
                onClick={() => setSourceKind('url')}
              >
                Fetch from URL
              </Button>
            </div>
          </div>

          {sourceKind === 'bytes' ? (
            <div className="space-y-1.5">
              <Label className="text-xs">.wasm file (optional now, upload later)</Label>
              <Input
                type="file"
                accept=".wasm,application/wasm"
                onChange={(e) => setFile(e.target.files?.[0] ?? null)}
              />
            </div>
          ) : (
            <>
              <div className="space-y-1.5">
                <Label className="text-xs">URL</Label>
                <Input
                  value={url}
                  onChange={(e) => setUrl(e.target.value)}
                  placeholder="https://example.com/my-plugin.wasm"
                />
              </div>
              <div className="space-y-1.5">
                <Label className="text-xs">sha256 (optional pin)</Label>
                <Input
                  value={sha256}
                  onChange={(e) => setSha256(e.target.value)}
                  placeholder="64 hex chars"
                  className="font-mono text-xs"
                />
              </div>
            </>
          )}

          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1.5">
              <Label className="text-xs">timeout_ms</Label>
              <Input
                type="number"
                min={1}
                max={5000}
                value={timeoutMs}
                onChange={(e) => setTimeoutMs(e.target.value)}
              />
            </div>
            <label className="flex cursor-pointer items-center gap-2 self-end rounded-md border p-2 hover:bg-muted/40">
              <Checkbox
                checked={failOpen}
                onCheckedChange={(c) => setFailOpen(!!c)}
              />
              <span className="text-xs">fail_open</span>
            </label>
          </div>

          <div className="space-y-1.5">
            <Label className="text-xs">config (JSON)</Label>
            <Suspense
              fallback={
                <div className="h-32 rounded border bg-muted/30 text-xs text-muted-foreground" />
              }
            >
              <MonacoJsonEditor
                height={140}
                value={configJson}
                onChange={setConfigJson}
              />
            </Suspense>
          </div>

          {error && (
            <div className="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive">
              {error}
            </div>
          )}
        </div>

        <DialogFooter>
          <Button variant="outline" onClick={handleClose}>
            Cancel
          </Button>
          <Button onClick={handleSubmit} disabled={create.isPending}>
            {create.isPending ? 'Creating…' : 'Create'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

