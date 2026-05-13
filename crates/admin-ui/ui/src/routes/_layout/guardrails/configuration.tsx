import { Link, createFileRoute, useNavigate } from '@tanstack/react-router';
import { Pencil, Shield } from 'lucide-react';
import { useMemo } from 'react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import type { GuardrailRule, Route as RouteEntity } from '@/lib/api/types';
import { useRoutes } from '@/lib/queries/routes';

export const Route = createFileRoute('/_layout/guardrails/configuration')({
  component: GuardrailsConfigPage,
});

function summarizeRule(rule: GuardrailRule): string {
  switch (rule.kind) {
    case 'regex_block':
      return `regex: /${rule.pattern}/`;
    case 'pii_redact':
      return `pii: ${(rule.categories ?? []).join(',') || 'all'}`;
    case 'max_tokens':
      return `max_tokens: ${rule.max_tokens}`;
    case 'openai_moderation':
      return `openai_moderation via ${rule.provider_id}`;
    case 'bedrock':
      return `bedrock ${rule.identifier}@${rule.version} (${rule.region})`;
  }
}

function GuardrailsConfigPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { data, isLoading, isError } = useRoutes();

  const rows = useMemo(() => {
    return (data?.list ?? [])
      .map((entry) => ({
        id: entry.key.replace('/routes/', ''),
        ...(entry.value as RouteEntity),
      }))
      .filter(
        (r) =>
          (r.guardrails?.input?.length ?? 0) > 0 ||
          (r.guardrails?.output?.length ?? 0) > 0,
      );
  }, [data]);

  const totals = useMemo(() => {
    const counts = {
      regex_block: 0,
      pii_redact: 0,
      max_tokens: 0,
      openai_moderation: 0,
      bedrock: 0,
    };
    for (const r of rows) {
      for (const rule of [
        ...(r.guardrails?.input ?? []),
        ...(r.guardrails?.output ?? []),
      ]) {
        counts[rule.kind]++;
      }
    }
    return counts;
  }, [rows]);

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Shield className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">
            {t('guardrailsConfig.title')}
          </h1>
        </div>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6">
        <p className="mb-4 text-sm text-muted-foreground">
          {t('guardrailsConfig.intro')}
        </p>

        <section className="mb-6 grid grid-cols-2 gap-3 md:grid-cols-4">
          {(['regex_block', 'pii_redact', 'max_tokens', 'openai_moderation', 'bedrock'] as const).map(
            (k) => (
              <div key={k} className="rounded-lg border bg-card px-4 py-3">
                <p className="text-xs text-muted-foreground">
                  {t(`guardrailsConfig.types.${k}`)}
                </p>
                <p className="mt-1 text-xl font-semibold tabular-nums">
                  {totals[k]}
                </p>
              </div>
            ),
          )}
        </section>

        {isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : isError ? (
          <p className="text-sm text-destructive">{t('routes.loadError')}</p>
        ) : rows.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {t('guardrailsConfig.empty')}{' '}
            <Link to="/routing-rules" className="underline underline-offset-2">
              {t('guardrailsConfig.emptyAction')}
            </Link>
          </p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                <th className="py-2 font-medium">
                  {t('guardrailsConfig.col.route')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('guardrailsConfig.col.input')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('guardrailsConfig.col.output')}
                </th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('common.action')}
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <tr key={r.id} className="border-b align-top hover:bg-muted/40">
                  <td className="py-2 font-medium">{r.name}</td>
                  <td className="px-3 py-2">
                    <RuleList rules={r.guardrails?.input ?? []} />
                  </td>
                  <td className="px-3 py-2">
                    <RuleList rules={r.guardrails?.output ?? []} />
                  </td>
                  <td className="px-3 py-2 text-right">
                    <Button
                      variant="ghost"
                      size="icon-lg"
                      title={t('common.edit')}
                      onClick={() =>
                        navigate({
                          to: '/routing-rules/$id',
                          params: { id: r.id },
                        })
                      }
                    >
                      <Pencil />
                    </Button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </div>
  );
}

function RuleList({ rules }: { rules: GuardrailRule[] }) {
  if (rules.length === 0) {
    return <span className="text-xs text-muted-foreground">—</span>;
  }
  return (
    <div className="flex flex-wrap gap-1">
      {rules.map((rule, i) => (
        <Badge key={i} variant="outline" className="font-mono text-[10px]">
          {summarizeRule(rule)}
        </Badge>
      ))}
    </div>
  );
}
