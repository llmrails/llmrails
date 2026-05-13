import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { ServerForm } from '@/components/mcp/server-form';
import { Button } from '@/components/ui/button';
import type { McpServer } from '@/lib/api/types';
import { useCreateMcpServer } from '@/lib/queries/mcp';

export const Route = createFileRoute('/_layout/mcp/registry/create')({
  component: McpServerCreatePage,
});

function McpServerCreatePage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const create = useCreateMcpServer();

  async function handleSubmit(value: McpServer) {
    await create.mutateAsync(value);
    navigate({ to: '/mcp/registry' });
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <h1 className="flex-1 text-xl font-semibold">{t('mcp.registry.title')}</h1>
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
          <h2 className="text-base font-semibold">
            {t('mcp.registry.createTitle')}
          </h2>
          <ServerForm
            onSubmit={handleSubmit}
            onCancel={() => navigate({ to: '/mcp/registry' })}
            submitLabel={t('mcp.registry.createBtn')}
            isPending={create.isPending}
            error={create.error?.message}
          />
        </div>
      </div>
    </div>
  );
}
