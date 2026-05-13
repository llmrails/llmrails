import type { LucideIcon } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';

interface StubPageProps {
  titleKey: string;
  descriptionKey: string;
  icon: LucideIcon;
}

export function StubPage({ titleKey, descriptionKey, icon: Icon }: StubPageProps) {
  const { t } = useTranslation();

  return (
    <>
      <PageHeader>
        <div className="flex items-center gap-3">
          <h1 className="text-base font-semibold">{t(titleKey)}</h1>
          <Badge variant="secondary">{t('stub.comingSoon')}</Badge>
        </div>
      </PageHeader>

      <div className="flex flex-1 items-center justify-center overflow-auto p-6">
        <div className="flex max-w-md flex-col items-center text-center">
          <div className="mb-5 flex h-14 w-14 items-center justify-center rounded-2xl border bg-muted/40">
            <Icon className="h-6 w-6 text-muted-foreground" />
          </div>
          <h2 className="mb-2 text-lg font-semibold">{t(titleKey)}</h2>
          <p className="text-sm text-muted-foreground">{t(descriptionKey)}</p>
          <p className="mt-6 text-xs text-muted-foreground">
            {t('stub.notWiredYet')}
          </p>
        </div>
      </div>
    </>
  );
}
