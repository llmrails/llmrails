import { Link, Outlet, createFileRoute, useRouterState } from '@tanstack/react-router';
import { Cog, Database, FileText, Lock, Plug, Activity } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';

export const Route = createFileRoute('/_layout/settings')({
  component: SettingsLayout,
});

interface IndexEntry {
  to: '/settings/caching' | '/settings/compatibility' | '/settings/logging' | '/settings/performance' | '/settings/security';
  icon: LucideIcon;
  titleKey: string;
  descKey: string;
}

const ENTRIES: IndexEntry[] = [
  { to: '/settings/caching', icon: Database, titleKey: 'nav.caching', descKey: 'settingsIndex.caching' },
  { to: '/settings/compatibility', icon: Plug, titleKey: 'nav.compatibility', descKey: 'settingsIndex.compatibility' },
  { to: '/settings/logging', icon: FileText, titleKey: 'nav.logging', descKey: 'settingsIndex.logging' },
  { to: '/settings/performance', icon: Activity, titleKey: 'nav.performance', descKey: 'settingsIndex.performance' },
  { to: '/settings/security', icon: Lock, titleKey: 'nav.security', descKey: 'settingsIndex.security' },
];

function SettingsLayout() {
  const pathname = useRouterState({ select: (s) => s.location.pathname });
  // Children own the chrome under /settings/<name>. Render the index
  // grid only on the bare `/settings` route.
  if (pathname !== '/settings') {
    return <Outlet />;
  }
  return <SettingsIndex />;
}

function SettingsIndex() {
  const { t } = useTranslation();
  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Cog className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('settingsIndex.title')}</h1>
        </div>
      </PageHeader>
      <div className="flex-1 overflow-auto p-6">
        <p className="mb-5 text-sm text-muted-foreground">
          {t('settingsIndex.intro')}
        </p>
        <div className="grid grid-cols-1 gap-3 md:grid-cols-2 lg:grid-cols-3">
          {ENTRIES.map((e) => {
            const Icon = e.icon;
            return (
              <Link
                key={e.to}
                to={e.to}
                className="group rounded-xl border bg-card p-4 transition-colors hover:border-primary/40"
              >
                <div className="flex items-center gap-2">
                  <Icon className="h-4 w-4 text-muted-foreground group-hover:text-primary" />
                  <span className="text-sm font-semibold">{t(e.titleKey)}</span>
                </div>
                <p className="mt-2 text-xs text-muted-foreground">
                  {t(e.descKey)}
                </p>
              </Link>
            );
          })}
        </div>
      </div>
    </div>
  );
}
