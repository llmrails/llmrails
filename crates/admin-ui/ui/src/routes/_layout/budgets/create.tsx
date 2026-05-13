import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { BudgetForm } from '@/components/budgets/budget-form';
import { PageHeader } from '@/components/layout/page-header';
import { Button } from '@/components/ui/button';
import type { Budget } from '@/lib/api/types';
import { useCreateBudget } from '@/lib/queries/budgets';

export const Route = createFileRoute('/_layout/budgets/create')({
  component: BudgetCreatePage,
});

function BudgetCreatePage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const create = useCreateBudget();

  async function handleSubmit(value: Budget) {
    await create.mutateAsync(value);
    navigate({ to: '/budgets' });
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <h1 className="flex-1 text-xl font-semibold">{t('budgets.title')}</h1>
        <Button
          variant="ghost"
          size="icon"
          onClick={() => navigate({ to: '/budgets' })}
          aria-label={t('common.close')}
        >
          <X className="h-5 w-5" />
        </Button>
      </PageHeader>
      <div className="flex-1 overflow-auto bg-muted/20 p-5">
        <div className="mx-auto max-w-3xl space-y-6">
          <h2 className="text-base font-semibold">{t('budgets.createTitle')}</h2>
          <BudgetForm
            onSubmit={handleSubmit}
            onCancel={() => navigate({ to: '/budgets' })}
            submitLabel={t('budgets.createBtn')}
            isPending={create.isPending}
            error={create.error?.message}
          />
        </div>
      </div>
    </div>
  );
}
