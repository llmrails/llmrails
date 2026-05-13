import { createFileRoute } from '@tanstack/react-router';
import { Copy, Network } from 'lucide-react';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { teamsQ, usersQ } from '@/lib/queries/governance';

export const Route = createFileRoute('/_layout/governance/scim')({
  component: ScimPage,
});

function ScimPage() {
  const { t } = useTranslation();
  const users = usersQ.useList();
  const teams = teamsQ.useList();
  const [copied, setCopied] = useState<string | null>(null);

  const baseUrl =
    typeof window !== 'undefined'
      ? `${window.location.protocol}//${window.location.host}/scim/v2`
      : '/scim/v2';

  async function copy(s: string, id: string) {
    try {
      await navigator.clipboard.writeText(s);
      setCopied(id);
      setTimeout(() => setCopied(null), 1500);
    } catch {
      /* ignore */
    }
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Network className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('scim.title')}</h1>
        </div>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6 space-y-6">
        <p className="text-sm text-muted-foreground">{t('scim.intro')}</p>

        <section className="grid grid-cols-1 gap-3 md:grid-cols-2">
          <div className="rounded-xl border bg-card p-4">
            <p className="text-xs text-muted-foreground">
              {t('scim.tiles.users')}
            </p>
            <p className="mt-1 text-2xl font-semibold tabular-nums">
              {users.data?.total ?? '—'}
            </p>
          </div>
          <div className="rounded-xl border bg-card p-4">
            <p className="text-xs text-muted-foreground">
              {t('scim.tiles.groups')}
            </p>
            <p className="mt-1 text-2xl font-semibold tabular-nums">
              {teams.data?.total ?? '—'}
            </p>
          </div>
        </section>

        <section className="rounded-xl border bg-card">
          <header className="border-b px-4 py-3">
            <h2 className="text-sm font-semibold">{t('scim.endpoints')}</h2>
          </header>
          <div className="divide-y">
            <EndpointRow
              method="GET / POST"
              path={`${baseUrl}/Users`}
              hint={t('scim.endpointHints.users')}
              onCopy={(s) => copy(s, 'users')}
              copied={copied === 'users'}
            />
            <EndpointRow
              method="GET / PUT / DELETE"
              path={`${baseUrl}/Users/{id}`}
              hint={t('scim.endpointHints.user')}
              onCopy={(s) => copy(s, 'user')}
              copied={copied === 'user'}
            />
            <EndpointRow
              method="GET / POST"
              path={`${baseUrl}/Groups`}
              hint={t('scim.endpointHints.groups')}
              onCopy={(s) => copy(s, 'groups')}
              copied={copied === 'groups'}
            />
            <EndpointRow
              method="GET / PUT / DELETE"
              path={`${baseUrl}/Groups/{id}`}
              hint={t('scim.endpointHints.group')}
              onCopy={(s) => copy(s, 'group')}
              copied={copied === 'group'}
            />
          </div>
        </section>

        <section className="rounded-xl border bg-card">
          <header className="border-b px-4 py-3">
            <h2 className="text-sm font-semibold">{t('scim.auth')}</h2>
          </header>
          <div className="space-y-2 p-4 text-sm">
            <p className="text-muted-foreground">{t('scim.authIntro')}</p>
            <pre className="mt-2 overflow-x-auto rounded-md bg-muted px-3 py-2 font-mono text-xs">
              Authorization: Bearer &lt;admin-key&gt;
            </pre>
          </div>
        </section>

        <section className="rounded-xl border bg-card">
          <header className="border-b px-4 py-3">
            <h2 className="text-sm font-semibold">{t('scim.example')}</h2>
          </header>
          <div className="p-4">
            <pre className="overflow-x-auto rounded-md bg-muted px-3 py-2 font-mono text-xs">
{`curl -s ${baseUrl}/Users \\
  -H "Authorization: Bearer admin" \\
  -H "Content-Type: application/scim+json" \\
  -d '{
    "schemas":["urn:ietf:params:scim:schemas:core:2.0:User"],
    "userName":"alice@example.com",
    "name": { "givenName": "Alice", "familyName": "Smith" },
    "active": true
  }'`}
            </pre>
          </div>
        </section>
      </div>
    </div>
  );
}

interface EndpointRowProps {
  method: string;
  path: string;
  hint: string;
  onCopy: (s: string) => void;
  copied: boolean;
}

function EndpointRow({ method, path, hint, onCopy, copied }: EndpointRowProps) {
  return (
    <div className="flex items-center gap-3 px-4 py-3">
      <Badge variant="secondary" className="font-mono text-[10px]">
        {method}
      </Badge>
      <code className="flex-1 truncate font-mono text-xs">{path}</code>
      <span className="hidden text-xs text-muted-foreground md:inline">{hint}</span>
      <Button variant="ghost" size="icon" onClick={() => onCopy(path)}>
        <Copy className="h-4 w-4" />
        <span className="sr-only">copy</span>
      </Button>
      {copied && <span className="text-xs text-emerald-600">copied</span>}
    </div>
  );
}
