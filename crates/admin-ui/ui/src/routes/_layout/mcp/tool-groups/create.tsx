import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { GroupForm } from '@/components/mcp/group-form';
import { Button } from '@/components/ui/button';
import type { McpToolGroup } from '@/lib/api/types';
import { useCreateMcpToolGroup } from '@/lib/queries/mcp';

export const Route = createFileRoute('/_layout/mcp/tool-groups/create')({
  component: ToolGroupCreatePage,
});

function ToolGroupCreatePage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const create = useCreateMcpToolGroup();

  async function handleSubmit(value: McpToolGroup) {
    await create.mutateAsync(value);
    navigate({ to: '/mcp/tool-groups' });
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <h1 className="flex-1 text-xl font-semibold">
          {t('mcp.toolGroups.title')}
        </h1>
        <Button
          variant="ghost"
          size="icon"
          onClick={() => navigate({ to: '/mcp/tool-groups' })}
          aria-label={t('common.close')}
        >
          <X className="h-5 w-5" />
        </Button>
      </PageHeader>
      <div className="flex-1 overflow-auto bg-muted/20 p-5">
        <div className="mx-auto max-w-3xl space-y-6">
          <h2 className="text-base font-semibold">
            {t('mcp.toolGroups.createTitle')}
          </h2>
          <GroupForm
            onSubmit={handleSubmit}
            onCancel={() => navigate({ to: '/mcp/tool-groups' })}
            submitLabel={t('mcp.toolGroups.createBtn')}
            isPending={create.isPending}
            error={create.error?.message}
          />
        </div>
      </div>
    </div>
  );
}
