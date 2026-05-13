import { createFileRoute } from '@tanstack/react-router';
import { FileText, RefreshCw } from 'lucide-react';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from '@/components/ui/sheet';
import type { LogEvent } from '@/lib/api/types';
import { useLogs } from '@/lib/queries/logs';

export const Route = createFileRoute('/_layout/logs')({
  component: LogsPage,
});

function LogsPage() {
  const { t } = useTranslation();
  const [status, setStatus] = useState<'all' | 'ok' | 'error'>('all');
  const [contains, setContains] = useState('');
  const [model, setModel] = useState('');
  const [selected, setSelected] = useState<LogEvent | null>(null);

  const filters = {
    limit: 100,
    status: status === 'all' ? undefined : status,
    contains: contains.trim() || undefined,
    model_name: model.trim() || undefined,
  };
  const { data, isLoading, isError, refetch, isRefetching } = useLogs(filters);

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <FileText className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('logs.title')}</h1>
        </div>
        <div className="ml-auto flex items-center gap-2">
          {data && (
            <span className="text-sm text-muted-foreground">
              {t('logs.count', { count: data.total })}
            </span>
          )}
          <Button
            variant="outline"
            size="sm"
            onClick={() => refetch()}
            disabled={isRefetching}
          >
            <RefreshCw
              className={`mr-1.5 h-3.5 w-3.5 ${isRefetching ? 'animate-spin' : ''}`}
            />
            {t('common.refresh')}
          </Button>
        </div>
      </PageHeader>

      <div className="flex flex-1 flex-col overflow-hidden">
        <div className="flex items-center gap-2 border-b bg-muted/20 px-6 py-3">
          <Select
            value={status}
            onValueChange={(v) => setStatus(v as typeof status)}
          >
            <SelectTrigger className="w-40">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="all">{t('logs.filter.allStatuses')}</SelectItem>
              <SelectItem value="ok">{t('logs.filter.ok')}</SelectItem>
              <SelectItem value="error">{t('logs.filter.error')}</SelectItem>
            </SelectContent>
          </Select>
          <Input
            className="w-56"
            placeholder={t('logs.filter.modelPlaceholder')}
            value={model}
            onChange={(e) => setModel(e.target.value)}
          />
          <Input
            className="flex-1"
            placeholder={t('logs.filter.containsPlaceholder')}
            value={contains}
            onChange={(e) => setContains(e.target.value)}
          />
        </div>

        <div className="flex-1 overflow-auto">
          {isLoading ? (
            <p className="px-6 py-4 text-sm text-muted-foreground">
              {t('common.loading')}
            </p>
          ) : isError ? (
            <p className="px-6 py-4 text-sm text-destructive">
              {t('logs.loadError')}
            </p>
          ) : !data || data.list.length === 0 ? (
            <p className="px-6 py-4 text-sm text-muted-foreground">
              {t('logs.empty')}
            </p>
          ) : (
            <table className="w-full text-sm">
              <thead className="sticky top-0 bg-background">
                <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                  <th className="px-6 py-2 font-medium">{t('logs.col.ts')}</th>
                  <th className="px-3 py-2 font-medium">
                    {t('logs.col.status')}
                  </th>
                  <th className="px-3 py-2 font-medium">
                    {t('logs.col.model')}
                  </th>
                  <th className="px-3 py-2 font-medium">
                    {t('logs.col.latency')}
                  </th>
                  <th className="px-3 py-2 font-medium">
                    {t('logs.col.tokens')}
                  </th>
                  <th className="px-3 py-2 font-medium">
                    {t('logs.col.cost')}
                  </th>
                </tr>
              </thead>
              <tbody>
                {data.list.map((row) => (
                  <tr
                    key={row.request_id}
                    onClick={() => setSelected(row)}
                    className="cursor-pointer border-b transition-colors hover:bg-muted/40"
                  >
                    <td className="whitespace-nowrap px-6 py-2 font-mono text-xs text-muted-foreground">
                      {formatTs(row.ts)}
                    </td>
                    <td className="px-3 py-2">
                      <Badge
                        variant={row.status === 'ok' ? 'secondary' : 'destructive'}
                      >
                        {row.status === 'ok'
                          ? 'ok'
                          : row.error_class ?? 'error'}
                      </Badge>
                      {row.streamed && (
                        <Badge variant="outline" className="ml-1">
                          stream
                        </Badge>
                      )}
                    </td>
                    <td className="px-3 py-2">
                      <span className="font-medium">{row.requested_model}</span>
                      {row.requested_model !== row.model_name && (
                        <span className="ml-1 text-xs text-muted-foreground">
                          → {row.model_name}
                        </span>
                      )}
                    </td>
                    <td className="px-3 py-2 text-xs text-muted-foreground">
                      {row.latency_ms} ms
                    </td>
                    <td className="px-3 py-2 text-xs text-muted-foreground">
                      {row.input_tokens}/{row.output_tokens}
                    </td>
                    <td className="px-3 py-2 text-xs text-muted-foreground">
                      {row.cost_usd != null ? `$${row.cost_usd.toFixed(6)}` : '—'}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </div>

      <Sheet
        open={!!selected}
        onOpenChange={(open) => !open && setSelected(null)}
      >
        <SheetContent side="right" className="w-[min(720px,92vw)] overflow-auto">
          {selected && (
            <>
              <SheetHeader className="pr-12">
                <SheetTitle className="truncate font-mono text-sm">
                  {selected.request_id}
                </SheetTitle>
                <SheetDescription>
                  {formatTs(selected.ts)} · {selected.requested_model} ·{' '}
                  {selected.latency_ms} ms
                </SheetDescription>
              </SheetHeader>
              <div className="space-y-4 px-4 pb-6">
                <DetailRow label={t('logs.detail.status')}>
                  <Badge
                    variant={selected.status === 'ok' ? 'secondary' : 'destructive'}
                  >
                    {selected.status}
                  </Badge>
                  {selected.error_class && (
                    <span className="ml-2 text-xs text-muted-foreground">
                      {selected.error_class}
                    </span>
                  )}
                  {selected.http_status && (
                    <span className="ml-2 text-xs text-muted-foreground">
                      HTTP {selected.http_status}
                    </span>
                  )}
                </DetailRow>
                <DetailRow label={t('logs.detail.tokens')}>
                  <span className="text-sm">
                    in={selected.input_tokens} · out={selected.output_tokens} ·
                    total={selected.total_tokens}
                  </span>
                </DetailRow>
                <DetailRow label={t('logs.detail.cost')}>
                  <span className="text-sm">
                    {selected.cost_usd != null
                      ? `$${selected.cost_usd.toFixed(6)}`
                      : '—'}
                  </span>
                </DetailRow>
                <DetailRow label={t('logs.detail.scope')}>
                  <div className="space-y-1 font-mono text-xs text-muted-foreground">
                    <div>key: {selected.key_id}</div>
                    <div>
                      model: {selected.model_name} ({selected.model_id})
                    </div>
                    <div>
                      provider: {selected.provider_type} ({selected.provider_id})
                    </div>
                    <div>upstream: {selected.upstream_model}</div>
                  </div>
                </DetailRow>
                {selected.request_body && (
                  <DetailRow label={t('logs.detail.request')}>
                    <pre className="max-h-80 overflow-auto rounded-md border bg-muted/30 p-3 text-xs">
                      {tryPrettyJson(selected.request_body)}
                    </pre>
                  </DetailRow>
                )}
                {selected.response_body && (
                  <DetailRow label={t('logs.detail.response')}>
                    <pre className="max-h-80 overflow-auto rounded-md border bg-muted/30 p-3 text-xs">
                      {tryPrettyJson(selected.response_body)}
                    </pre>
                  </DetailRow>
                )}
              </div>
            </>
          )}
        </SheetContent>
      </Sheet>
    </div>
  );
}

function DetailRow({
  label,
  children,
}: {
  label: string;
  children: React.ReactNode;
}) {
  return (
    <div>
      <p className="mb-1 text-xs uppercase tracking-wide text-muted-foreground">
        {label}
      </p>
      {children}
    </div>
  );
}

function formatTs(ts: number): string {
  // Backend serializes as fractional unix seconds.
  const d = new Date(ts * 1000);
  return d.toLocaleString();
}

function tryPrettyJson(s: string): string {
  try {
    return JSON.stringify(JSON.parse(s), null, 2);
  } catch {
    return s;
  }
}
