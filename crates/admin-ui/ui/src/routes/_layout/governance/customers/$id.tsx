import { createFileRoute, useNavigate, useParams } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';

import { CustomerForm } from '@/components/governance/customer-form';
import { FormShell } from '@/components/governance/form-shell';
import type { Customer } from '@/lib/api/types';
import { customersQ } from '@/lib/queries/governance';

export const Route = createFileRoute('/_layout/governance/customers/$id')({
  component: CustomerEditPage,
});

function CustomerEditPage() {
  const { t } = useTranslation();
  const { id } = useParams({ from: '/_layout/governance/customers/$id' });
  const navigate = useNavigate();
  const { data, isLoading, isError } = customersQ.useOne(id);
  const update = customersQ.useUpdate(id);

  async function handleSubmit(value: Customer) {
    await update.mutateAsync(value);
    navigate({ to: '/governance/customers' });
  }

  return (
    <FormShell
      title={t('customers.editTitle')}
      heading={t('customers.editTitle')}
      onClose={() => navigate({ to: '/governance/customers' })}
    >
      {isLoading ? (
        <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
      ) : isError || !data ? (
        <p className="text-sm text-destructive">{t('customers.loadError')}</p>
      ) : (
        <CustomerForm
          initial={data.value}
          nameLocked
          onSubmit={handleSubmit}
          onCancel={() => navigate({ to: '/governance/customers' })}
          submitLabel={t('common.saveChanges')}
          isPending={update.isPending}
          error={update.error?.message}
        />
      )}
    </FormShell>
  );
}
