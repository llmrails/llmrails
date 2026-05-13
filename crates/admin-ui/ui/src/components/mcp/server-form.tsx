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
import type { McpServer, McpTransport } from '@/lib/api/types';

interface ServerFormProps {
  initial?: McpServer;
  onSubmit: (value: McpServer) => void | Promise<void>;
  onCancel: () => void;
  submitLabel: string;
  isPending: boolean;
  error?: string;
  nameLocked?: boolean;
}

interface HeaderRow {
  key: string;
  value: string;
}

export function ServerForm({
  initial,
  onSubmit,
  onCancel,
  submitLabel,
  isPending,
  error,
  nameLocked,
}: ServerFormProps) {
  const { t } = useTranslation();
  const [name, setName] = useState(initial?.name ?? '');
  const [description, setDescription] = useState(initial?.description ?? '');
  const [transport, setTransport] = useState<McpTransport>(
    initial?.transport ?? 'streamable_http',
  );
  const [url, setUrl] = useState(initial?.url ?? '');
  const [timeoutMs, setTimeoutMs] = useState<string>(
    initial?.timeout_ms != null ? String(initial.timeout_ms) : '10000',
  );
  const [refreshSecs, setRefreshSecs] = useState<string>(
    initial?.refresh_interval_secs != null
      ? String(initial.refresh_interval_secs)
      : '60',
  );
  const [enabled, setEnabled] = useState<boolean>(initial?.enabled ?? true);
  const [headers, setHeaders] = useState<HeaderRow[]>(
    Object.entries(initial?.headers ?? {}).map(([key, value]) => ({ key, value })),
  );
  const [clientError, setClientError] = useState<string>();

  function setHeader(idx: number, patch: Partial<HeaderRow>) {
    setHeaders((curr) =>
      curr.map((h, i) => (i === idx ? { ...h, ...patch } : h)),
    );
  }
  function addHeader() {
    setHeaders((curr) => [...curr, { key: '', value: '' }]);
  }
  function removeHeader(idx: number) {
    setHeaders((curr) => curr.filter((_, i) => i !== idx));
  }

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setClientError(undefined);
    const trimmedName = name.trim();
    if (!trimmedName) {
      setClientError(t('mcp.form.nameRequired'));
      return;
    }
    if (!/^[a-zA-Z0-9_.-]+$/.test(trimmedName)) {
      setClientError(t('mcp.form.nameInvalid'));
      return;
    }
    const trimmedUrl = url.trim();
    if (!/^https?:\/\//.test(trimmedUrl)) {
      setClientError(t('mcp.form.urlInvalid'));
      return;
    }
    const tm = Number(timeoutMs);
    if (!Number.isFinite(tm) || tm < 100 || tm > 300_000) {
      setClientError(t('mcp.form.timeoutInvalid'));
      return;
    }
    const rs = Number(refreshSecs);
    if (!Number.isFinite(rs) || rs < 5 || rs > 3600) {
      setClientError(t('mcp.form.refreshInvalid'));
      return;
    }
    const headersObj: Record<string, string> = {};
    for (const h of headers) {
      const k = h.key.trim();
      if (!k) continue;
      headersObj[k] = h.value;
    }
    void onSubmit({
      name: trimmedName,
      transport,
      url: trimmedUrl,
      enabled,
      timeout_ms: tm,
      refresh_interval_secs: rs,
      ...(description.trim() ? { description: description.trim() } : {}),
      ...(Object.keys(headersObj).length ? { headers: headersObj } : {}),
    });
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-5">
      <section className="space-y-4 rounded-xl border bg-card p-5">
        <h3 className="text-sm font-semibold">{t('mcp.form.basics')}</h3>
        <div className="grid gap-4 md:grid-cols-2">
          <Field label={t('mcp.form.name')}>
            <Input
              required
              disabled={nameLocked}
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="github-mcp"
            />
          </Field>
          <Field label={t('mcp.form.transport')}>
            <Select
              value={transport}
              onValueChange={(v) => setTransport(v as McpTransport)}
            >
              <SelectTrigger>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="streamable_http">streamable_http</SelectItem>
                <SelectItem value="sse">sse (planned)</SelectItem>
              </SelectContent>
            </Select>
          </Field>
          <Field
            label={t('mcp.form.url')}
            hint={t('mcp.form.urlHint')}
          >
            <Input
              required
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              placeholder="https://mcp.example.com/mcp"
            />
          </Field>
          <Field label={t('mcp.form.description')}>
            <Input
              value={description}
              onChange={(e) => setDescription(e.target.value)}
            />
          </Field>
          <Field label={t('mcp.form.timeoutMs')}>
            <Input
              required
              type="number"
              min={100}
              max={300000}
              step={100}
              value={timeoutMs}
              onChange={(e) => setTimeoutMs(e.target.value)}
            />
          </Field>
          <Field label={t('mcp.form.refreshSecs')}>
            <Input
              required
              type="number"
              min={5}
              max={3600}
              value={refreshSecs}
              onChange={(e) => setRefreshSecs(e.target.value)}
            />
          </Field>
          <Field label={t('mcp.form.enabled')}>
            <label className="flex items-center gap-2 text-sm">
              <input
                type="checkbox"
                checked={enabled}
                onChange={(e) => setEnabled(e.target.checked)}
              />
              {enabled
                ? t('mcp.form.enabledOn')
                : t('mcp.form.enabledOff')}
            </label>
          </Field>
        </div>
      </section>

      <section className="space-y-3 rounded-xl border bg-card p-5">
        <div className="flex items-center justify-between">
          <div>
            <h3 className="text-sm font-semibold">{t('mcp.form.headers')}</h3>
            <p className="mt-1 text-xs text-muted-foreground">
              {t('mcp.form.headersHint')}
            </p>
          </div>
          <Button type="button" variant="outline" size="sm" onClick={addHeader}>
            <Plus className="mr-1 h-3.5 w-3.5" />
            {t('mcp.form.addHeader')}
          </Button>
        </div>
        {headers.length === 0 ? (
          <p className="text-xs text-muted-foreground">
            {t('mcp.form.noHeaders')}
          </p>
        ) : (
          <div className="space-y-2">
            {headers.map((h, idx) => (
              <div key={idx} className="flex items-center gap-2">
                <Input
                  placeholder="Header-Name"
                  value={h.key}
                  onChange={(e) => setHeader(idx, { key: e.target.value })}
                  className="flex-1"
                />
                <Input
                  placeholder="value"
                  value={h.value}
                  onChange={(e) => setHeader(idx, { value: e.target.value })}
                  className="flex-1"
                />
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  onClick={() => removeHeader(idx)}
                >
                  <Trash2 className="h-4 w-4 text-destructive" />
                </Button>
              </div>
            ))}
          </div>
        )}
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
  hint,
}: {
  label: string;
  children: React.ReactNode;
  hint?: string;
}) {
  return (
    <div className="space-y-1.5">
      <Label className="text-xs font-medium text-muted-foreground">
        {label}
      </Label>
      {children}
      {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
    </div>
  );
}
