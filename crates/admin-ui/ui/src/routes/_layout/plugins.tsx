import { createFileRoute } from '@tanstack/react-router';
import { Activity, Play, Plus, Puzzle, Trash2, Upload } from 'lucide-react';
import { useState } from 'react';

import { PageHeader } from '@/components/layout/page-header';
import { PluginCreateDialog } from '@/components/plugins/create-dialog';
import { PluginEventsDrawer } from '@/components/plugins/events-drawer';
import { PluginTestDrawer } from '@/components/plugins/test-drawer';
import { PluginUploadDialog } from '@/components/plugins/upload-dialog';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
  useDeletePlugin,
  usePlugins,
  useUpdatePlugin,
} from '@/lib/queries/plugins';
import type { Plugin } from '@/lib/api/types';

export const Route = createFileRoute('/_layout/plugins')({
  component: PluginsPage,
});

interface PluginRow extends Plugin {
  id: string;
}

function PluginsPage() {
  const { data, isLoading, isError } = usePlugins();
  const del = useDeletePlugin();

  const [createOpen, setCreateOpen] = useState(false);
  const [uploadFor, setUploadFor] = useState<PluginRow | null>(null);
  const [eventsFor, setEventsFor] = useState<PluginRow | null>(null);
  const [testFor, setTestFor] = useState<PluginRow | null>(null);

  const rows: PluginRow[] = (data?.list ?? []).map((e) => ({
    id: e.key.replace(/^\/plugins\//, ''),
    ...e.value,
  }));

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Puzzle className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">Plugins</h1>
        </div>
        <Button
          size="lg"
          className="ml-auto"
          onClick={() => setCreateOpen(true)}
        >
          <Plus className="mr-1.5 h-4 w-4" />
          Add plugin
        </Button>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6">
        {isLoading ? (
          <p className="text-sm text-muted-foreground">Loading…</p>
        ) : isError ? (
          <p className="text-sm text-destructive">
            Failed to load plugins. Check the admin API key in the top bar.
          </p>
        ) : rows.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            No plugins yet. Click <span className="font-medium">Add plugin</span>{' '}
            to upload your first <span className="font-mono">.wasm</span>.
          </p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                <th className="py-2 font-medium">Name</th>
                <th className="px-3 py-2 font-medium">Source</th>
                <th className="px-3 py-2 font-medium">Hooks</th>
                <th className="px-3 py-2 font-medium">Policy</th>
                <th className="px-3 py-2 font-medium">Enabled</th>
                <th className="px-3 py-2 text-right font-medium">Actions</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <PluginListRow
                  key={r.id}
                  row={r}
                  onUpload={() => setUploadFor(r)}
                  onEvents={() => setEventsFor(r)}
                  onTest={() => setTestFor(r)}
                  onDelete={() => del.mutate(r.id)}
                />
              ))}
            </tbody>
          </table>
        )}
      </div>

      <PluginCreateDialog
        open={createOpen}
        onClose={() => setCreateOpen(false)}
      />
      <PluginUploadDialog
        pluginId={uploadFor?.id ?? null}
        pluginName={uploadFor?.name}
        onClose={() => setUploadFor(null)}
      />
      <PluginEventsDrawer
        pluginId={eventsFor?.id ?? null}
        pluginName={eventsFor?.name}
        onClose={() => setEventsFor(null)}
      />
      <PluginTestDrawer
        pluginId={testFor?.id ?? null}
        pluginName={testFor?.name}
        onClose={() => setTestFor(null)}
      />
    </div>
  );
}

interface RowProps {
  row: PluginRow;
  onUpload: () => void;
  onEvents: () => void;
  onTest: () => void;
  onDelete: () => void;
}

function PluginListRow({ row, onUpload, onEvents, onTest, onDelete }: RowProps) {
  const update = useUpdatePlugin(row.id);
  const enabled = row.enabled ?? true;

  function toggleEnabled() {
    update.mutate({ ...row, enabled: !enabled });
  }

  const sourceLabel = row.source.type === 'bytes' ? 'bytes' : 'url';

  return (
    <tr className="border-b align-top hover:bg-muted/40">
      <td className="py-2 font-medium">{row.name}</td>
      <td className="px-3 py-2">
        <Badge variant="outline" className="font-mono text-xs">
          {sourceLabel}
        </Badge>
      </td>
      <td className="px-3 py-2">
        <div className="flex flex-wrap gap-1">
          {row.hooks.map((h) => (
            <Badge key={h} variant="outline" className="font-mono text-xs">
              {h}
            </Badge>
          ))}
        </div>
      </td>
      <td className="px-3 py-2 text-xs text-muted-foreground">
        <div>timeout {row.timeout_ms ?? 50}ms</div>
        <div>
          {row.fail_open ?? true ? 'fail-open' : 'fail-closed'}
          {row.required ? ' • required' : ''}
        </div>
      </td>
      <td className="px-3 py-2">
        <Checkbox
          checked={enabled}
          onCheckedChange={toggleEnabled}
          disabled={update.isPending}
        />
      </td>
      <td className="px-3 py-2 text-right">
        <Button
          variant="ghost"
          size="icon-lg"
          title="Upload .wasm"
          onClick={onUpload}
        >
          <Upload />
        </Button>
        <Button
          variant="ghost"
          size="icon-lg"
          title="Recent events"
          onClick={onEvents}
        >
          <Activity />
        </Button>
        <Button
          variant="ghost"
          size="icon-lg"
          title="Test plugin"
          onClick={onTest}
        >
          <Play />
        </Button>
        <Button
          variant="destructive"
          size="icon-lg"
          title="Delete"
          onClick={onDelete}
        >
          <Trash2 />
        </Button>
      </td>
    </tr>
  );
}
