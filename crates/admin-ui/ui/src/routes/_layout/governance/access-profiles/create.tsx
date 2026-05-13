import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';

import { AccessProfileForm } from '@/components/governance/access-profile-form';
import { FormShell } from '@/components/governance/form-shell';
import type { AccessProfile } from '@/lib/api/types';
import { accessProfilesQ } from '@/lib/queries/governance';

export const Route = createFileRoute(
  '/_layout/governance/access-profiles/create',
)({
  component: AccessProfileCreatePage,
});

function AccessProfileCreatePage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const create = accessProfilesQ.useCreate();

  async function handleSubmit(value: AccessProfile) {
    await create.mutateAsync(value);
    navigate({ to: '/governance/access-profiles' });
  }

  return (
    <FormShell
      title={t('accessProfiles.title')}
      heading={t('accessProfiles.createTitle')}
      onClose={() => navigate({ to: '/governance/access-profiles' })}
    >
      <AccessProfileForm
        onSubmit={handleSubmit}
        onCancel={() => navigate({ to: '/governance/access-profiles' })}
        submitLabel={t('accessProfiles.createBtn')}
        isPending={create.isPending}
        error={create.error?.message}
      />
    </FormShell>
  );
}
