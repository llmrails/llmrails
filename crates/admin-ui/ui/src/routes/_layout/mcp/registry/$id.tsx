import { createFileRoute, useNavigate, useParams } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { ServerForm } from '@/components/mcp/server-form';
import { Button } from '@/components/ui/button';
import type { McpServer } from '@/lib/api/types';
import { useMcpServer, useUpdateMcpServer } from '@/lib/queries/mcp';

export const Route = createFileRoute('/_layout/mcp/registry/$id')({
  component: McpServerEditPage,
});

function McpServerEditPage() {
  const { t } = useTranslation();
  const { id } = useParams({ from: '/_layout/mcp/registry/$id' });
  const navigate = useNavigate();
  const { data, isLoading, isError } = useMcpServer(id);
  const update = useUpdateMcpServer(id);

  async function handleSubmit(value: McpServer) {
    await update.mutateAsync(value);
    navigate({ to: '/mcp/registry' });
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <h1 className="flex-1 text-xl font-semibold">
          {t('mcp.registry.editTitle')}
        </h1>
        <Button
          variant="ghost"
          size="icon"
          onClick={() => navigate({ to: '/mcp/registry' })}
          aria-label={t('common.close')}
        >
          <X className="h-5 w-5" />
        </Button>
      </PageHeader>
      <div className="flex-1 overflow-auto bg-muted/20 p-5">
        <div className="mx-auto max-w-3xl space-y-6">
          {isLoading ? (
            <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
          ) : isError || !data ? (
            <p className="text-sm text-destructive">
              {t('mcp.registry.loadError')}
            </p>
          ) : (
            <ServerForm
              initial={data.value}
              nameLocked
              onSubmit={handleSubmit}
              onCancel={() => navigate({ to: '/mcp/registry' })}
              submitLabel={t('common.saveChanges')}
              isPending={update.isPending}
              error={update.error?.message}
            />
          )}
        </div>
      </div>
    </div>
  );
}
