import { createFileRoute } from '@tanstack/react-router';
import { RefreshCw, ScrollText } from 'lucide-react';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { useAuditLog } from '@/lib/queries/logs';

export const Route = createFileRoute('/_layout/audit-logs')({
  component: AuditLogsPage,
});

function AuditLogsPage() {
  const { t } = useTranslation();
  const [resource, setResource] = useState('');
  const [actor, setActor] = useState('');

  const filters = {
    limit: 200,
    resource: resource.trim() || undefined,
    actor: actor.trim() || undefined,
  };
  const { data, isLoading, isError, refetch, isRefetching } =
    useAuditLog(filters);

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <ScrollText className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('auditLogs.title')}</h1>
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
          <Input
            className="w-56"
            placeholder={t('auditLogs.filter.resourcePlaceholder')}
            value={resource}
            onChange={(e) => setResource(e.target.value)}
          />
          <Input
            className="w-56"
            placeholder={t('auditLogs.filter.actorPlaceholder')}
            value={actor}
            onChange={(e) => setActor(e.target.value)}
          />
        </div>

        <div className="flex-1 overflow-auto">
          {isLoading ? (
            <p className="px-6 py-4 text-sm text-muted-foreground">
              {t('common.loading')}
            </p>
          ) : isError ? (
            <p className="px-6 py-4 text-sm text-destructive">
              {t('auditLogs.loadError')}
            </p>
          ) : !data || data.list.length === 0 ? (
            <p className="px-6 py-4 text-sm text-muted-foreground">
              {t('auditLogs.empty')}
            </p>
          ) : (
            <table className="w-full text-sm">
              <thead className="sticky top-0 bg-background">
                <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                  <th className="px-6 py-2 font-medium">
                    {t('auditLogs.col.ts')}
                  </th>
                  <th className="px-3 py-2 font-medium">
                    {t('auditLogs.col.actor')}
                  </th>
                  <th className="px-3 py-2 font-medium">
                    {t('auditLogs.col.action')}
                  </th>
                  <th className="px-3 py-2 font-medium">
                    {t('auditLogs.col.resource')}
                  </th>
                  <th className="px-3 py-2 font-medium">
                    {t('auditLogs.col.path')}
                  </th>
                  <th className="px-3 py-2 font-medium">
                    {t('auditLogs.col.status')}
                  </th>
                </tr>
              </thead>
              <tbody>
                {data.list.map((row, i) => (
                  <tr key={i} className="border-b hover:bg-muted/40">
                    <td className="whitespace-nowrap px-6 py-2 font-mono text-xs text-muted-foreground">
                      {formatTs(row.ts)}
                    </td>
                    <td className="px-3 py-2 font-mono text-xs">{row.actor}</td>
                    <td className="px-3 py-2">
                      <Badge
                        variant={
                          row.action === 'delete' ? 'destructive' : 'secondary'
                        }
                      >
                        {row.action}
                      </Badge>
                    </td>
                    <td className="px-3 py-2">
                      <span className="font-medium">{row.resource}</span>
                      {row.resource_id && (
                        <span className="ml-1 font-mono text-xs text-muted-foreground">
                          {row.resource_id.slice(0, 8)}
                        </span>
                      )}
                    </td>
                    <td className="px-3 py-2 font-mono text-xs text-muted-foreground">
                      {row.path}
                    </td>
                    <td className="px-3 py-2 text-xs">
                      <Badge
                        variant={row.status >= 400 ? 'destructive' : 'secondary'}
                      >
                        {row.status}
                      </Badge>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </div>
    </div>
  );
}

function formatTs(ts: number): string {
  return new Date(ts * 1000).toLocaleString();
}
