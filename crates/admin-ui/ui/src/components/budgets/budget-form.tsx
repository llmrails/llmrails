import { useState } from 'react';
import { useTranslation } from 'react-i18next';

import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import type { Budget, BudgetAction, Period, ScopeKind } from '@/lib/api/types';

interface BudgetFormProps {
  initial?: Budget;
  onSubmit: (value: Budget) => void | Promise<void>;
  onCancel: () => void;
  submitLabel: string;
  isPending: boolean;
  error?: string;
}

export function BudgetForm({
  initial,
  onSubmit,
  onCancel,
  submitLabel,
  isPending,
  error,
}: BudgetFormProps) {
  const { t } = useTranslation();
  const [name, setName] = useState(initial?.name ?? '');
  const [scopeKind, setScopeKind] = useState<ScopeKind>(
    initial?.scope_kind ?? 'key',
  );
  const [scopeId, setScopeId] = useState(initial?.scope_id ?? '');
  const [period, setPeriod] = useState<Period>(initial?.period ?? 'daily');
  const [limit, setLimit] = useState<string>(
    initial ? String(initial.limit_usd) : '10.00',
  );
  const [action, setAction] = useState<BudgetAction>(initial?.action ?? 'warn');
  const [clientError, setClientError] = useState<string>();

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setClientError(undefined);
    const limit_usd = Number(limit);
    if (!Number.isFinite(limit_usd) || limit_usd < 0) {
      setClientError(t('budgets.form.limitInvalid'));
      return;
    }
    const trimmedScopeId = scopeId.trim();
    const trimmedName = name.trim();
    if (!trimmedName) {
      setClientError(t('budgets.form.nameRequired'));
      return;
    }
    if (!trimmedScopeId) {
      setClientError(t('budgets.form.scopeIdRequired'));
      return;
    }
    void onSubmit({
      name: trimmedName,
      scope_kind: scopeKind,
      scope_id: trimmedScopeId,
      period,
      limit_usd,
      action,
    });
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-5">
      <section className="space-y-4 rounded-xl border bg-card p-5">
        <h3 className="text-sm font-semibold">{t('budgets.form.basics')}</h3>
        <div className="grid gap-4 md:grid-cols-2">
          <Field label={t('budgets.form.name')}>
            <Input
              required
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </Field>
          <Field label={t('budgets.form.scopeKind')}>
            <Select
              value={scopeKind}
              onValueChange={(v) => setScopeKind(v as ScopeKind)}
            >
              <SelectTrigger>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="key">key</SelectItem>
                <SelectItem value="model">model</SelectItem>
                <SelectItem value="provider">provider</SelectItem>
              </SelectContent>
            </Select>
          </Field>
          <Field label={t('budgets.form.scopeId')}>
            <Input
              required
              value={scopeId}
              onChange={(e) => setScopeId(e.target.value)}
              placeholder={t('budgets.form.scopeIdPlaceholder')}
            />
          </Field>
          <Field label={t('budgets.form.period')}>
            <Select
              value={period}
              onValueChange={(v) => setPeriod(v as Period)}
            >
              <SelectTrigger>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="daily">daily</SelectItem>
                <SelectItem value="monthly">monthly</SelectItem>
              </SelectContent>
            </Select>
          </Field>
          <Field label={t('budgets.form.limit')}>
            <Input
              type="number"
              step="0.01"
              min="0"
              value={limit}
              onChange={(e) => setLimit(e.target.value)}
            />
          </Field>
          <Field label={t('budgets.form.action')}>
            <Select
              value={action}
              onValueChange={(v) => setAction(v as BudgetAction)}
            >
              <SelectTrigger>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="warn">warn</SelectItem>
                <SelectItem value="block">block</SelectItem>
              </SelectContent>
            </Select>
          </Field>
        </div>
      </section>

      {(clientError ?? error) && (
        <p className="rounded-md bg-destructive/10 px-3 py-2 text-sm text-destructive">
          {clientError ?? error}
        </p>
      )}

      <div className="flex items-center justify-end gap-2">
        <Button type="button" variant="outline" onClick={onCancel}>
          {t('common.cancel')}
        </Button>
        <Button type="submit" disabled={isPending}>
          {isPending ? t('common.saving') : submitLabel}
        </Button>
      </div>
    </form>
  );
}

function Field({
  label,
  children,
}: {
  label: string;
  children: React.ReactNode;
}) {
  return (
    <div className="space-y-1.5">
      <Label className="text-xs font-medium text-muted-foreground">
        {label}
      </Label>
      {children}
    </div>
  );
}
