import { createFileRoute } from '@tanstack/react-router';
import { Lock } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { InfoPage } from '@/components/layout/info-page';

export const Route = createFileRoute('/_layout/settings/security')({
  component: SecurityPage,
});

function SecurityPage() {
  const { t } = useTranslation();
  return (
    <InfoPage
      icon={Lock}
      title={t('settingsSecurity.title')}
      intro={t('settingsSecurity.intro')}
      badgeKey="settingsSecurity.readOnly"
      sections={[
        {
          title: t('settingsSecurity.adminAuth.title'),
          rows: [
            {
              label: 'admin keys',
              value: 'config.yaml → deployment.admin.admin_key[]',
              hint: t('settingsSecurity.adminAuth.adminKeyHint'),
            },
            {
              label: 'access profile',
              value: 'optional per admin key',
              hint: t('settingsSecurity.adminAuth.profileHint'),
            },
            {
              label: 'authorization header',
              value: 'Bearer <key>',
              hint: t('settingsSecurity.adminAuth.headerHint'),
            },
          ],
        },
        {
          title: t('settingsSecurity.proxyAuth.title'),
          rows: [
            {
              label: 'proxy keys',
              value: 'managed via /apikeys',
              hint: t('settingsSecurity.proxyAuth.proxyKeyHint'),
            },
            {
              label: 'governance links',
              value: 'owner_user_id / team_id / customer_id / access_profile_id',
              hint: t('settingsSecurity.proxyAuth.governanceHint'),
            },
          ],
        },
        {
          title: t('settingsSecurity.transport.title'),
          rows: [
            {
              label: 'TLS',
              value: 'via axum-server (tls-openssl)',
              hint: t('settingsSecurity.transport.tlsHint'),
            },
            {
              label: 'webhook signing',
              value: 'HMAC-SHA256 (x-llmrails-signature)',
              hint: t('settingsSecurity.transport.webhookHint'),
            },
            {
              label: 'audit trail',
              value: 'in-memory ring (2000 entries)',
              hint: t('settingsSecurity.transport.auditHint'),
            },
          ],
        },
      ]}
    />
  );
}
