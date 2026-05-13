import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';

import { CustomerForm } from '@/components/governance/customer-form';
import { FormShell } from '@/components/governance/form-shell';
import type { Customer } from '@/lib/api/types';
import { customersQ } from '@/lib/queries/governance';

export const Route = createFileRoute('/_layout/governance/customers/create')({
  component: CustomerCreatePage,
});

function CustomerCreatePage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const create = customersQ.useCreate();

  async function handleSubmit(value: Customer) {
    await create.mutateAsync(value);
    navigate({ to: '/governance/customers' });
  }

  return (
    <FormShell
      title={t('customers.title')}
      heading={t('customers.createTitle')}
      onClose={() => navigate({ to: '/governance/customers' })}
    >
      <CustomerForm
        onSubmit={handleSubmit}
        onCancel={() => navigate({ to: '/governance/customers' })}
        submitLabel={t('customers.createBtn')}
        isPending={create.isPending}
        error={create.error?.message}
      />
    </FormShell>
  );
}
