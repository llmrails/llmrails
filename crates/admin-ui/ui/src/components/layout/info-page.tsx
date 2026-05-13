import type { LucideIcon } from 'lucide-react';
import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';

export interface InfoRow {
  label: string;
  value: ReactNode;
  hint?: string;
}

export interface InfoSection {
  title: string;
  rows: InfoRow[];
}

interface InfoPageProps {
  icon: LucideIcon;
  title: string;
  intro: string;
  badgeKey?: string;
  sections: InfoSection[];
  footer?: ReactNode;
}

/**
 * Shared read-only "tuning knob" page layout for the Settings group.
 * Each section renders a label / value / hint table — no inputs yet
 * since these are surfaces over config.yaml that require a restart
 * to change.
 */
export function InfoPage({
  icon: Icon,
  title,
  intro,
  badgeKey,
  sections,
  footer,
}: InfoPageProps) {
  const { t } = useTranslation();
  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Icon className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{title}</h1>
          {badgeKey && (
            <Badge variant="outline">{t(badgeKey)}</Badge>
          )}
        </div>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6 space-y-6">
        <p className="text-sm text-muted-foreground">{intro}</p>

        {sections.map((section) => (
          <section key={section.title} className="rounded-xl border bg-card">
            <header className="border-b px-4 py-3 text-sm font-semibold">
              {section.title}
            </header>
            <table className="w-full text-sm">
              <tbody>
                {section.rows.map((row, i) => (
                  <tr key={i} className="border-b last:border-b-0">
                    <td className="w-1/3 px-4 py-2 align-top text-xs text-muted-foreground">
                      {row.label}
                    </td>
                    <td className="px-3 py-2 align-top font-mono text-xs">
                      {row.value}
                    </td>
                    <td className="px-3 py-2 align-top text-xs text-muted-foreground">
                      {row.hint ?? ''}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </section>
        ))}

        {footer}
      </div>
    </div>
  );
}
