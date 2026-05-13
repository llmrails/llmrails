import { createFileRoute } from '@tanstack/react-router';
import { Building2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { EntityListPage } from '@/components/governance/entity-list';
import { customersQ } from '@/lib/queries/governance';

export const Route = createFileRoute('/_layout/governance/customers/')({
  component: CustomersPage,
});

function CustomersPage() {
  const { t } = useTranslation();
  const query = customersQ.useList();
  const del = customersQ.useDelete();

  return (
    <EntityListPage
      icon={Building2}
      title={t('customers.title')}
      addLabel={t('customers.add')}
      loadError={t('customers.loadError')}
      empty={t('customers.empty')}
      emptyAction={t('customers.emptyAction')}
      basePath="/governance/customers"
      keyPrefix="/customers/"
      query={query}
      onDelete={(id) => del.mutate(id)}
      columns={[
        {
          header: t('customers.col.name'),
          cell: (c) => c.name,
          className: 'py-2 font-medium',
        },
        {
          header: t('customers.col.contact'),
          cell: (c) => (
            <span className="text-xs text-muted-foreground">
              {c.contact_email ?? '—'}
            </span>
          ),
        },
        {
          header: t('customers.col.externalId'),
          cell: (c) => (
            <span className="font-mono text-xs text-muted-foreground">
              {c.external_id ?? '—'}
            </span>
          ),
        },
      ]}
    />
  );
}
