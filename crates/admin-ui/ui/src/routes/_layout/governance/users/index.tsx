import { createFileRoute } from '@tanstack/react-router';
import { Users } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { EntityListPage } from '@/components/governance/entity-list';
import { Badge } from '@/components/ui/badge';
import { usersQ } from '@/lib/queries/governance';

export const Route = createFileRoute('/_layout/governance/users/')({
  component: UsersPage,
});

function UsersPage() {
  const { t } = useTranslation();
  const query = usersQ.useList();
  const del = usersQ.useDelete();

  return (
    <EntityListPage
      icon={Users}
      title={t('users.title')}
      addLabel={t('users.add')}
      loadError={t('users.loadError')}
      empty={t('users.empty')}
      emptyAction={t('users.emptyAction')}
      basePath="/governance/users"
      keyPrefix="/users/"
      query={query}
      onDelete={(id) => del.mutate(id)}
      columns={[
        {
          header: t('users.col.email'),
          cell: (u) => <span className="font-mono text-xs">{u.email}</span>,
          className: 'py-2 font-medium',
        },
        { header: t('users.col.name'), cell: (u) => u.name },
        {
          header: t('users.col.status'),
          cell: (u) => (
            <Badge variant={u.status === 'disabled' ? 'destructive' : 'secondary'}>
              {u.status ?? 'active'}
            </Badge>
          ),
        },
      ]}
    />
  );
}
