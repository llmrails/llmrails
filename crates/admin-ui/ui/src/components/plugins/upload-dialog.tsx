import { useRef, useState } from 'react';
import { Upload } from 'lucide-react';

import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Label } from '@/components/ui/label';
import { ApiClientError } from '@/lib/api/client';
import { useUploadPlugin } from '@/lib/queries/plugins';

interface UploadDialogProps {
  pluginId: string | null;
  pluginName?: string;
  onClose: () => void;
}

export function PluginUploadDialog({
  pluginId,
  pluginName,
  onClose,
}: UploadDialogProps) {
  const upload = useUploadPlugin();
  const inputRef = useRef<HTMLInputElement>(null);
  const [file, setFile] = useState<File | null>(null);
  const [result, setResult] = useState<{ size: number; sha256: string } | null>(
    null,
  );
  const [error, setError] = useState<string | null>(null);

  const open = pluginId !== null;
  const reset = () => {
    setFile(null);
    setResult(null);
    setError(null);
  };

  async function handleUpload() {
    if (!pluginId || !file) return;
    setError(null);
    try {
      const r = await upload.mutateAsync({ id: pluginId, file });
      setResult({ size: r.size, sha256: r.sha256 });
    } catch (e) {
      if (e instanceof ApiClientError) {
        setError(e.body.error_msg || `Upload failed (${e.status})`);
      } else {
        setError((e as Error).message);
      }
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(o) => {
        if (!o) {
          reset();
          onClose();
        }
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Upload plugin binary</DialogTitle>
          <DialogDescription>
            Replaces the bytes for{' '}
            <span className="font-mono">{pluginName ?? pluginId}</span>. The
            running gateway picks up the new module within ~50 ms.
          </DialogDescription>
        </DialogHeader>

        <div className="space-y-3">
          <Label
            htmlFor="plugin-file"
            className="block rounded-md border border-dashed p-6 text-center text-sm text-muted-foreground hover:bg-muted/40 cursor-pointer"
          >
            <Upload className="mx-auto mb-2 h-6 w-6" />
            {file ? (
              <>
                <span className="font-medium">{file.name}</span>
                <span className="ml-2 text-xs">
                  ({(file.size / 1024).toFixed(1)} KB)
                </span>
              </>
            ) : (
              <>Click to choose a .wasm file</>
            )}
            <input
              ref={inputRef}
              id="plugin-file"
              type="file"
              accept=".wasm,application/wasm"
              className="hidden"
              onChange={(e) => {
                setResult(null);
                setError(null);
                setFile(e.target.files?.[0] ?? null);
              }}
            />
          </Label>

          {result && (
            <div className="rounded-md bg-emerald-50 px-3 py-2 text-xs text-emerald-800 dark:bg-emerald-900/30 dark:text-emerald-200">
              Uploaded {result.size.toLocaleString()} bytes • sha256{' '}
              <span className="font-mono">{result.sha256.slice(0, 12)}…</span>
            </div>
          )}
          {error && (
            <div className="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive">
              {error}
            </div>
          )}
        </div>

        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            Close
          </Button>
          <Button
            onClick={handleUpload}
            disabled={!file || upload.isPending}
          >
            {upload.isPending ? 'Uploading…' : 'Upload'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
