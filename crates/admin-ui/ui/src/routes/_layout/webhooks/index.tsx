import { Link, createFileRoute, useNavigate } from '@tanstack/react-router';
import { Network, Pencil, Plus, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { useDeleteWebhook, useWebhooks } from '@/lib/queries/webhooks';

export const Route = createFileRoute('/_layout/webhooks/')({
  component: WebhooksListPage,
});

function WebhooksListPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { data, isLoading, isError } = useWebhooks();
  const del = useDeleteWebhook();

  const rows = (data?.list ?? []).map((e) => ({
    id: e.key.replace('/webhooks/', ''),
    ...e.value,
  }));

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Network className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('webhooks.title')}</h1>
        </div>
        <Button asChild size="lg" className="ml-auto">
          <Link to="/webhooks/create">
            <Plus className="mr-1.5 h-4 w-4" />
            {t('webhooks.add')}
          </Link>
        </Button>
      </PageHeader>
      <div className="flex-1 overflow-auto p-6">
        {isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : isError ? (
          <p className="text-sm text-destructive">{t('webhooks.loadError')}</p>
        ) : rows.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {t('webhooks.empty')}{' '}
            <Link to="/webhooks/create" className="underline underline-offset-2">
              {t('webhooks.emptyAction')}
            </Link>
          </p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                <th className="py-2 font-medium">{t('webhooks.col.name')}</th>
                <th className="px-3 py-2 font-medium">
                  {t('webhooks.col.url')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('webhooks.col.events')}
                </th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('common.action')}
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <tr key={r.id} className="border-b hover:bg-muted/40">
                  <td className="py-2 font-medium">{r.name}</td>
                  <td className="px-3 py-2 font-mono text-xs text-muted-foreground">
                    {r.url}
                  </td>
                  <td className="px-3 py-2">
                    <div className="flex flex-wrap gap-1">
                      {r.events.map((e) => (
                        <Badge key={e} variant="outline">
                          {e}
                        </Badge>
                      ))}
                    </div>
                  </td>
                  <td className="px-3 py-2 text-right">
                    <Button
                      variant="ghost"
                      size="icon-lg"
                      onClick={() =>
                        navigate({ to: '/webhooks/$id', params: { id: r.id } })
                      }
                    >
                      <Pencil />
                    </Button>
                    <Button
                      variant="destructive"
                      size="icon-lg"
                      onClick={() => del.mutate(r.id)}
                    >
                      <Trash2 />
                    </Button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </div>
  );
}
