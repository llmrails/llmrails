import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';

import { FormShell } from '@/components/governance/form-shell';
import { UserForm } from '@/components/governance/user-form';
import type { User } from '@/lib/api/types';
import { usersQ } from '@/lib/queries/governance';

export const Route = createFileRoute('/_layout/governance/users/create')({
  component: UserCreatePage,
});

function UserCreatePage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const create = usersQ.useCreate();

  async function handleSubmit(value: User) {
    await create.mutateAsync(value);
    navigate({ to: '/governance/users' });
  }

  return (
    <FormShell
      title={t('users.title')}
      heading={t('users.createTitle')}
      onClose={() => navigate({ to: '/governance/users' })}
    >
      <UserForm
        onSubmit={handleSubmit}
        onCancel={() => navigate({ to: '/governance/users' })}
        submitLabel={t('users.createBtn')}
        isPending={create.isPending}
        error={create.error?.message}
      />
    </FormShell>
  );
}
