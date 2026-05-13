import { Link, createFileRoute } from '@tanstack/react-router';
import { Check, Minus, Shield } from 'lucide-react';
import { useMemo } from 'react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import {
  PERMISSION_ACTIONS,
  PERMISSION_RESOURCES,
  type AccessProfile,
} from '@/lib/api/types';
import { useApiKeys } from '@/lib/queries/apikeys';
import { accessProfilesQ } from '@/lib/queries/governance';

export const Route = createFileRoute('/_layout/governance/rbac')({
  component: RbacPage,
});

function RbacPage() {
  const { t } = useTranslation();
  const profiles = accessProfilesQ.useList();
  const apikeys = useApiKeys();

  const profileRows = (profiles.data?.list ?? []).map((e) => ({
    id: e.key.replace('/access_profiles/', ''),
    ...(e.value as AccessProfile),
  }));

  const keyRows = (apikeys.data?.list ?? []).map((e) => ({
    id: e.key.replace('/apikeys/', ''),
    ...e.value,
  }));

  const keysByProfile = useMemo(() => {
    const map = new Map<string, typeof keyRows>();
    for (const k of keyRows) {
      const pid = k.access_profile_id ?? '__none__';
      const arr = map.get(pid) ?? [];
      arr.push(k);
      map.set(pid, arr);
    }
    return map;
  }, [keyRows]);

  const permissionLookup = useMemo(() => {
    const m = new Map<string, Set<string>>();
    for (const p of profileRows) {
      for (const perm of p.permissions) {
        const key = `${p.id}:${perm.resource}`;
        m.set(key, new Set(perm.actions));
      }
    }
    return m;
  }, [profileRows]);

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Shield className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('rbac.title')}</h1>
        </div>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6 space-y-6">
        <p className="text-sm text-muted-foreground">{t('rbac.intro')}</p>

        <section className="rounded-xl border bg-card">
          <header className="flex items-center justify-between border-b px-4 py-3">
            <h2 className="text-sm font-semibold">{t('rbac.profilesMatrix')}</h2>
            <Link
              to="/governance/access-profiles"
              className="text-xs text-muted-foreground underline-offset-2 hover:underline"
            >
              {t('rbac.manageProfiles')}
            </Link>
          </header>
          {profileRows.length === 0 ? (
            <p className="p-4 text-sm text-muted-foreground">
              {t('rbac.noProfiles')}
            </p>
          ) : (
            <div className="overflow-x-auto">
              <table className="min-w-full text-sm">
                <thead>
                  <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                    <th className="px-4 py-2 font-medium">
                      {t('rbac.col.resource')}
                    </th>
                    {profileRows.map((p) => (
                      <th
                        key={p.id}
                        className="px-3 py-2 text-center font-medium"
                      >
                        {p.name}
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {PERMISSION_RESOURCES.map((r) => (
                    <tr key={r} className="border-b hover:bg-muted/40">
                      <td className="px-4 py-2 font-mono text-xs">{r}</td>
                      {profileRows.map((p) => {
                        const actions =
                          permissionLookup.get(`${p.id}:${r}`) ?? new Set();
                        return (
                          <td
                            key={p.id}
                            className="px-3 py-2 text-center font-mono text-[10px]"
                          >
                            {actions.size === 0 ? (
                              <Minus className="mx-auto h-3 w-3 text-muted-foreground" />
                            ) : (
                              <span className="inline-flex items-center gap-0.5">
                                {PERMISSION_ACTIONS.map((a) => (
                                  <ActionBadge
                                    key={a}
                                    active={actions.has(a)}
                                    label={a[0].toUpperCase()}
                                  />
                                ))}
                              </span>
                            )}
                          </td>
                        );
                      })}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </section>

        <section className="rounded-xl border bg-card">
          <header className="flex items-center justify-between border-b px-4 py-3">
            <h2 className="text-sm font-semibold">
              {t('rbac.keysByProfile')}
            </h2>
            <Link
              to="/apikeys"
              className="text-xs text-muted-foreground underline-offset-2 hover:underline"
            >
              {t('rbac.manageKeys')}
            </Link>
          </header>
          <div className="divide-y">
            {[...profileRows, { id: '__none__', name: t('rbac.unassigned'), permissions: [] as AccessProfile['permissions'] }].map((p) => {
              const keys = keysByProfile.get(p.id) ?? [];
              return (
                <div key={p.id} className="px-4 py-3">
                  <div className="flex items-center gap-2">
                    <span className="text-sm font-semibold">{p.name}</span>
                    <Badge variant="secondary">{keys.length}</Badge>
                  </div>
                  {keys.length > 0 && (
                    <div className="mt-2 flex flex-wrap gap-1">
                      {keys.map((k) => (
                        <Badge
                          key={k.id}
                          variant="outline"
                          className="font-mono text-[10px]"
                        >
                          {k.id.slice(0, 8)}…
                        </Badge>
                      ))}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </section>
      </div>
    </div>
  );
}

function ActionBadge({ active, label }: { active: boolean; label: string }) {
  return (
    <span
      className={`inline-flex h-4 w-4 items-center justify-center rounded ${
        active
          ? 'bg-primary text-primary-foreground'
          : 'bg-muted text-muted-foreground'
      }`}
      title={label}
    >
      {active ? <Check className="h-2.5 w-2.5" /> : label}
    </span>
  );
}
