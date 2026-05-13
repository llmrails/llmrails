import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { RouteForm } from '@/components/routes/route-form';
import { Button } from '@/components/ui/button';
import type { Route as RouteEntity } from '@/lib/api/types';
import { useCreateRoute } from '@/lib/queries/routes';

export const Route = createFileRoute('/_layout/routing-rules/create')({
  component: RouteCreatePage,
});

function RouteCreatePage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const create = useCreateRoute();

  async function handleSubmit(value: RouteEntity) {
    await create.mutateAsync(value);
    navigate({ to: '/routing-rules' });
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <h1 className="flex-1 text-xl font-semibold">{t('routes.title')}</h1>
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
          <div>
            <h2 className="text-base font-semibold">{t('routes.createTitle')}</h2>
            <p className="mt-1 text-sm text-muted-foreground">
              {t('routes.createDesc')}
            </p>
          </div>
          <RouteForm
            onSubmit={handleSubmit}
            onCancel={() => navigate({ to: '/routing-rules' })}
            submitLabel={t('routes.createBtn')}
            isPending={create.isPending}
            error={create.error?.message}
          />
        </div>
      </div>
    </div>
  );
}
