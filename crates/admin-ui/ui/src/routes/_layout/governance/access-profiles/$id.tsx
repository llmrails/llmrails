import { createFileRoute, useNavigate, useParams } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';

import { AccessProfileForm } from '@/components/governance/access-profile-form';
import { FormShell } from '@/components/governance/form-shell';
import type { AccessProfile } from '@/lib/api/types';
import { accessProfilesQ } from '@/lib/queries/governance';

export const Route = createFileRoute(
  '/_layout/governance/access-profiles/$id',
)({
  component: AccessProfileEditPage,
});

function AccessProfileEditPage() {
  const { t } = useTranslation();
  const { id } = useParams({
    from: '/_layout/governance/access-profiles/$id',
  });
  const navigate = useNavigate();
  const { data, isLoading, isError } = accessProfilesQ.useOne(id);
  const update = accessProfilesQ.useUpdate(id);

  async function handleSubmit(value: AccessProfile) {
    await update.mutateAsync(value);
    navigate({ to: '/governance/access-profiles' });
  }

  return (
    <FormShell
      title={t('accessProfiles.editTitle')}
      heading={t('accessProfiles.editTitle')}
      onClose={() => navigate({ to: '/governance/access-profiles' })}
    >
      {isLoading ? (
        <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
      ) : isError || !data ? (
        <p className="text-sm text-destructive">
          {t('accessProfiles.loadError')}
        </p>
      ) : (
        <AccessProfileForm
          initial={data.value}
          nameLocked
          onSubmit={handleSubmit}
          onCancel={() => navigate({ to: '/governance/access-profiles' })}
          submitLabel={t('common.saveChanges')}
          isPending={update.isPending}
          error={update.error?.message}
        />
      )}
    </FormShell>
  );
}
