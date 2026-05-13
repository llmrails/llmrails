import { createFileRoute, useNavigate, useParams } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { GroupForm } from '@/components/mcp/group-form';
import { Button } from '@/components/ui/button';
import type { McpToolGroup } from '@/lib/api/types';
import { useMcpToolGroup, useUpdateMcpToolGroup } from '@/lib/queries/mcp';

export const Route = createFileRoute('/_layout/mcp/tool-groups/$id')({
  component: ToolGroupEditPage,
});

function ToolGroupEditPage() {
  const { t } = useTranslation();
  const { id } = useParams({ from: '/_layout/mcp/tool-groups/$id' });
  const navigate = useNavigate();
  const { data, isLoading, isError } = useMcpToolGroup(id);
  const update = useUpdateMcpToolGroup(id);

  async function handleSubmit(value: McpToolGroup) {
    await update.mutateAsync(value);
    navigate({ to: '/mcp/tool-groups' });
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <h1 className="flex-1 text-xl font-semibold">
          {t('mcp.toolGroups.editTitle')}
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
          {isLoading ? (
            <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
          ) : isError || !data ? (
            <p className="text-sm text-destructive">
              {t('mcp.toolGroups.loadError')}
            </p>
          ) : (
            <GroupForm
              initial={data.value}
              nameLocked
              onSubmit={handleSubmit}
              onCancel={() => navigate({ to: '/mcp/tool-groups' })}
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
