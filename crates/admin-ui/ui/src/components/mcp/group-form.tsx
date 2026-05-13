import { Plus, Trash2 } from 'lucide-react';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';

import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { useMcpServers } from '@/lib/queries/mcp';
import type { McpToolGroup, McpToolGroupServer } from '@/lib/api/types';

interface GroupFormProps {
  initial?: McpToolGroup;
  onSubmit: (value: McpToolGroup) => void | Promise<void>;
  onCancel: () => void;
  submitLabel: string;
  isPending: boolean;
  error?: string;
  nameLocked?: boolean;
}

export function GroupForm({
  initial,
  onSubmit,
  onCancel,
  submitLabel,
  isPending,
  error,
  nameLocked,
}: GroupFormProps) {
  const { t } = useTranslation();
  const servers = useMcpServers();
  const [name, setName] = useState(initial?.name ?? '');
  const [description, setDescription] = useState(initial?.description ?? '');
  const [enabled, setEnabled] = useState<boolean>(initial?.enabled ?? true);
  const [rows, setRows] = useState<McpToolGroupServer[]>(initial?.servers ?? []);
  const [clientError, setClientError] = useState<string>();

  const availableServers = (servers.data?.list ?? []).map((entry) => ({
    id: entry.key.replace('/mcp-servers/', ''),
    name: entry.value.name,
  }));

  function addRow(serverId: string) {
    if (!serverId) return;
    if (rows.some((r) => r.server_id === serverId)) return;
    setRows((curr) => [...curr, { server_id: serverId, allowed_tools: [] }]);
  }
  function removeRow(idx: number) {
    setRows((curr) => curr.filter((_, i) => i !== idx));
  }
  function setAllowed(idx: number, csv: string) {
    setRows((curr) =>
      curr.map((r, i) =>
        i === idx
          ? {
              ...r,
              allowed_tools: csv
                .split(',')
                .map((s) => s.trim())
                .filter(Boolean),
            }
          : r,
      ),
    );
  }

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setClientError(undefined);
    const trimmedName = name.trim();
    if (!trimmedName) {
      setClientError(t('mcp.groupForm.nameRequired'));
      return;
    }
    if (!/^[a-zA-Z0-9_.-]+$/.test(trimmedName)) {
      setClientError(t('mcp.groupForm.nameInvalid'));
      return;
    }
    if (rows.length === 0) {
      setClientError(t('mcp.groupForm.serverRequired'));
      return;
    }
    void onSubmit({
      name: trimmedName,
      enabled,
      servers: rows.map((r) => ({
        server_id: r.server_id,
        ...(r.allowed_tools && r.allowed_tools.length
          ? { allowed_tools: r.allowed_tools }
          : {}),
      })),
      ...(description.trim() ? { description: description.trim() } : {}),
    });
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-5">
      <section className="space-y-4 rounded-xl border bg-card p-5">
        <h3 className="text-sm font-semibold">{t('mcp.groupForm.basics')}</h3>
        <div className="grid gap-4 md:grid-cols-2">
          <Field label={t('mcp.groupForm.name')}>
            <Input
              required
              disabled={nameLocked}
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="github-tools"
            />
          </Field>
          <Field label={t('mcp.groupForm.description')}>
            <Input
              value={description}
              onChange={(e) => setDescription(e.target.value)}
            />
          </Field>
          <Field label={t('mcp.groupForm.enabled')}>
            <label className="flex items-center gap-2 text-sm">
              <input
                type="checkbox"
                checked={enabled}
                onChange={(e) => setEnabled(e.target.checked)}
              />
              {enabled
                ? t('mcp.groupForm.enabledOn')
                : t('mcp.groupForm.enabledOff')}
            </label>
          </Field>
        </div>
      </section>

      <section className="space-y-3 rounded-xl border bg-card p-5">
        <div>
          <h3 className="text-sm font-semibold">{t('mcp.groupForm.servers')}</h3>
          <p className="mt-1 text-xs text-muted-foreground">
            {t('mcp.groupForm.serversHint')}
          </p>
        </div>
        {rows.length === 0 ? (
          <p className="text-xs text-muted-foreground">
            {t('mcp.groupForm.noServers')}
          </p>
        ) : (
          <div className="space-y-2">
            {rows.map((r, idx) => {
              const meta = availableServers.find((s) => s.id === r.server_id);
              return (
                <div
                  key={r.server_id}
                  className="grid grid-cols-[1fr_2fr_auto] gap-2 rounded-md border bg-background p-3"
                >
                  <span className="self-center font-mono text-xs">
                    {meta?.name ?? r.server_id}
                  </span>
                  <Input
                    placeholder={t('mcp.groupForm.allowedHint')}
                    value={(r.allowed_tools ?? []).join(', ')}
                    onChange={(e) => setAllowed(idx, e.target.value)}
                  />
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon"
                    onClick={() => removeRow(idx)}
                  >
                    <Trash2 className="h-4 w-4 text-destructive" />
                  </Button>
                </div>
              );
            })}
          </div>
        )}
        <div className="flex items-center gap-2">
          <Select value="" onValueChange={addRow}>
            <SelectTrigger>
              <SelectValue
                placeholder={
                  availableServers.length === 0
                    ? t('mcp.groupForm.noAvailableServers')
                    : t('mcp.groupForm.addServer')
                }
              />
            </SelectTrigger>
            <SelectContent>
              {availableServers
                .filter((s) => !rows.some((r) => r.server_id === s.id))
                .map((s) => (
                  <SelectItem key={s.id} value={s.id}>
                    {s.name}
                  </SelectItem>
                ))}
            </SelectContent>
          </Select>
          <span className="text-xs text-muted-foreground">
            <Plus className="inline h-3.5 w-3.5" />
          </span>
        </div>
      </section>

      {(clientError ?? error) && (
        <p className="rounded-md bg-destructive/10 px-3 py-2 text-sm text-destructive">
          {clientError ?? error}
        </p>
      )}

      <div className="flex items-center justify-end gap-2">
        <Button type="button" variant="outline" onClick={onCancel}>
          {t('common.cancel')}
        </Button>
        <Button type="submit" disabled={isPending}>
          {isPending ? t('common.saving') : submitLabel}
        </Button>
      </div>
    </form>
  );
}

function Field({
  label,
  children,
}: {
  label: string;
  children: React.ReactNode;
}) {
  return (
    <div className="space-y-1.5">
      <Label className="text-xs font-medium text-muted-foreground">
        {label}
      </Label>
      {children}
    </div>
  );
}
