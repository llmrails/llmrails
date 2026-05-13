import { createFileRoute, useNavigate, useParams } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';

import { FormShell } from '@/components/governance/form-shell';
import { UserForm } from '@/components/governance/user-form';
import type { User } from '@/lib/api/types';
import { usersQ } from '@/lib/queries/governance';

export const Route = createFileRoute('/_layout/governance/users/$id')({
  component: UserEditPage,
});

function UserEditPage() {
  const { t } = useTranslation();
  const { id } = useParams({ from: '/_layout/governance/users/$id' });
  const navigate = useNavigate();
  const { data, isLoading, isError } = usersQ.useOne(id);
  const update = usersQ.useUpdate(id);

  async function handleSubmit(value: User) {
    await update.mutateAsync(value);
    navigate({ to: '/governance/users' });
  }

  return (
    <FormShell
      title={t('users.editTitle')}
      heading={t('users.editTitle')}
      onClose={() => navigate({ to: '/governance/users' })}
    >
      {isLoading ? (
        <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
      ) : isError || !data ? (
        <p className="text-sm text-destructive">{t('users.loadError')}</p>
      ) : (
        <UserForm
          initial={data.value}
          emailLocked
          onSubmit={handleSubmit}
          onCancel={() => navigate({ to: '/governance/users' })}
          submitLabel={t('common.saveChanges')}
          isPending={update.isPending}
          error={update.error?.message}
        />
      )}
    </FormShell>
  );
}
