import { createFileRoute, useNavigate, useParams } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { RouteForm } from '@/components/routes/route-form';
import { Button } from '@/components/ui/button';
import type { Route as RouteEntity } from '@/lib/api/types';
import { useRoute, useUpdateRoute } from '@/lib/queries/routes';

export const Route = createFileRoute('/_layout/routing-rules/$id')({
  component: RouteEditPage,
});

function RouteEditPage() {
  const { t } = useTranslation();
  const { id } = useParams({ from: '/_layout/routing-rules/$id' });
  const navigate = useNavigate();
  const { data, isLoading, isError } = useRoute(id);
  const update = useUpdateRoute(id);

  async function handleSubmit(value: RouteEntity) {
    await update.mutateAsync(value);
    navigate({ to: '/routing-rules' });
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <h1 className="flex-1 text-xl font-semibold">{t('routes.editTitle')}</h1>
        <Button
          variant="ghost"
          size="icon"
          onClick={() => navigate({ to: '/routing-rules' })}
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
            <p className="text-sm text-destructive">{t('routes.loadError')}</p>
          ) : (
            <RouteForm
              initial={data.value}
              onSubmit={handleSubmit}
              onCancel={() => navigate({ to: '/routing-rules' })}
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
