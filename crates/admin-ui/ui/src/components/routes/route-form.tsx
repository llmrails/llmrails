import { Plus, Trash2 } from 'lucide-react';
import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { MonacoJsonEditor } from '@/components/ui/monaco-json-editor';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { useMcpToolGroups } from '@/lib/queries/mcp';
import type { Route, RouteAttempt, RouteStrategy } from '@/lib/api/types';

interface RouteFormProps {
  initial?: Route;
  onSubmit: (value: Route) => void | Promise<void>;
  onCancel: () => void;
  submitLabel: string;
  isPending: boolean;
  error?: string;
}

export function RouteForm({
  initial,
  onSubmit,
  onCancel,
  submitLabel,
  isPending,
  error,
}: RouteFormProps) {
  const { t } = useTranslation();
  const [name, setName] = useState(initial?.name ?? '');
  const [strategy, setStrategy] = useState<RouteStrategy>(
    initial?.strategy ?? 'fallback',
  );
  const [attempts, setAttempts] = useState<RouteAttempt[]>(
    initial?.attempts ?? [{ model_name: '' }],
  );
  const [mcpGroups, setMcpGroups] = useState<string[]>(
    initial?.mcp_tool_groups ?? [],
  );
  const [mcpStreamingPassthrough, setMcpStreamingPassthrough] = useState<boolean>(
    initial?.mcp_streaming_passthrough ?? false,
  );
  const toolGroupsQuery = useMcpToolGroups();
  const availableGroups = (toolGroupsQuery.data?.list ?? [])
    .map((entry) => entry.value.name)
    .filter((n) => !mcpGroups.includes(n));

  const initialAdvanced = useMemo(
    () =>
      JSON.stringify(
        {
          retry_policy: initial?.retry_policy,
          cache: initial?.cache,
          guardrails: initial?.guardrails,
        },
        null,
        2,
      ),
    [initial],
  );
  const [advancedJson, setAdvancedJson] = useState(initialAdvanced);
  const [clientError, setClientError] = useState<string | undefined>();

  function updateAttempt(idx: number, patch: Partial<RouteAttempt>) {
    setAttempts((curr) =>
      curr.map((a, i) => (i === idx ? { ...a, ...patch } : a)),
    );
  }
  function addAttempt() {
    setAttempts((curr) => [...curr, { model_name: '' }]);
  }
  function removeAttempt(idx: number) {
    setAttempts((curr) => curr.filter((_, i) => i !== idx));
  }

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setClientError(undefined);
    const trimmedName = name.trim();
    if (!trimmedName) {
      setClientError(t('routes.form.nameRequired'));
      return;
    }
    const validAttempts = attempts
      .map((a) => ({
        model_name: a.model_name.trim(),
        weight: a.weight,
      }))
      .filter((a) => a.model_name);
    if (validAttempts.length === 0) {
      setClientError(t('routes.form.attemptsRequired'));
      return;
    }

    let parsed: {
      retry_policy?: Route['retry_policy'];
      cache?: Route['cache'];
      guardrails?: Route['guardrails'];
    } = {};
    try {
      parsed = advancedJson.trim() ? JSON.parse(advancedJson) : {};
    } catch {
      setClientError(t('routes.form.advancedInvalid'));
      return;
    }

    const value: Route = {
      name: trimmedName,
      strategy,
      attempts: validAttempts,
      ...(parsed.retry_policy ? { retry_policy: parsed.retry_policy } : {}),
      ...(parsed.cache ? { cache: parsed.cache } : {}),
      ...(parsed.guardrails ? { guardrails: parsed.guardrails } : {}),
      ...(mcpGroups.length ? { mcp_tool_groups: mcpGroups } : {}),
      ...(mcpStreamingPassthrough ? { mcp_streaming_passthrough: true } : {}),
    };
    void onSubmit(value);
  }

  function addGroup(name: string) {
    if (!name) return;
    setMcpGroups((curr) => (curr.includes(name) ? curr : [...curr, name]));
  }
  function removeGroup(name: string) {
    setMcpGroups((curr) => curr.filter((n) => n !== name));
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-5">
      <section className="space-y-4 rounded-xl border bg-card p-5">
        <h3 className="text-sm font-semibold">{t('routes.form.basics')}</h3>
        <div className="grid gap-4 md:grid-cols-2">
          <Field label={t('routes.form.name')}>
            <Input
              required
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={t('routes.form.namePlaceholder')}
            />
          </Field>
          <Field label={t('routes.form.strategy')}>
            <Select
              value={strategy}
              onValueChange={(v) => setStrategy(v as RouteStrategy)}
            >
              <SelectTrigger>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="fallback">fallback</SelectItem>
                <SelectItem value="weighted">weighted</SelectItem>
              </SelectContent>
            </Select>
          </Field>
        </div>
      </section>

      <section className="space-y-3 rounded-xl border bg-card p-5">
        <div className="flex items-center justify-between">
          <h3 className="text-sm font-semibold">{t('routes.form.attempts')}</h3>
          <Button type="button" variant="outline" size="sm" onClick={addAttempt}>
            <Plus className="mr-1 h-3.5 w-3.5" />
            {t('routes.form.addAttempt')}
          </Button>
        </div>
        <p className="text-xs text-muted-foreground">
          {t('routes.form.attemptsHint')}
        </p>
        <div className="space-y-2">
          {attempts.map((att, idx) => (
            <div key={idx} className="flex items-center gap-2">
              <span className="w-6 text-center font-mono text-xs text-muted-foreground">
                {idx + 1}.
              </span>
              <Input
                className="flex-1"
                value={att.model_name}
                onChange={(e) => updateAttempt(idx, { model_name: e.target.value })}
                placeholder={t('routes.form.modelNamePlaceholder')}
              />
              {strategy === 'weighted' && (
                <Input
                  className="w-24"
                  type="number"
                  min={0}
                  value={att.weight ?? ''}
                  onChange={(e) =>
                    updateAttempt(idx, {
                      weight:
                        e.target.value === ''
                          ? undefined
                          : Number(e.target.value),
                    })
                  }
                  placeholder="weight"
                />
              )}
              <Button
                type="button"
                variant="ghost"
                size="icon"
                onClick={() => removeAttempt(idx)}
                disabled={attempts.length === 1}
              >
                <Trash2 className="h-4 w-4 text-destructive" />
              </Button>
            </div>
          ))}
        </div>
      </section>

      <section className="space-y-3 rounded-xl border bg-card p-5">
        <div>
          <h3 className="text-sm font-semibold">
            {t('routes.form.mcpToolGroups')}
          </h3>
          <p className="mt-1 text-xs text-muted-foreground">
            {t('routes.form.mcpToolGroupsHint')}
          </p>
        </div>
        {mcpGroups.length > 0 && (
          <div className="flex flex-wrap gap-1.5">
            {mcpGroups.map((g) => (
              <Badge
                key={g}
                variant="secondary"
                className="cursor-pointer"
                onClick={() => removeGroup(g)}
                title={t('routes.form.mcpRemove')}
              >
                {g}
                <Trash2 className="ml-1.5 h-3 w-3" />
              </Badge>
            ))}
          </div>
        )}
        <Select value="" onValueChange={addGroup}>
          <SelectTrigger className="max-w-sm">
            <SelectValue
              placeholder={
                availableGroups.length === 0
                  ? mcpGroups.length === 0
                    ? t('routes.form.mcpNoGroups')
                    : t('routes.form.mcpAllPicked')
                  : t('routes.form.mcpAddGroup')
              }
            />
          </SelectTrigger>
          <SelectContent>
            {availableGroups.map((name) => (
              <SelectItem key={name} value={name}>
                {name}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <label
          className={`flex items-start gap-2 rounded-md border bg-background p-3 text-sm ${
            mcpGroups.length === 0 ? 'opacity-50' : ''
          }`}
        >
          <input
            type="checkbox"
            className="mt-0.5"
            checked={mcpStreamingPassthrough}
            disabled={mcpGroups.length === 0}
            onChange={(e) => setMcpStreamingPassthrough(e.target.checked)}
          />
          <span>
            <span className="font-medium">
              {t('routes.form.mcpStreamingPassthrough')}
            </span>
            <span className="ml-1 text-xs text-muted-foreground">
              {t('routes.form.mcpStreamingPassthroughHint')}
            </span>
          </span>
        </label>
      </section>

      <section className="space-y-3 rounded-xl border bg-card p-5">
        <div>
          <h3 className="text-sm font-semibold">{t('routes.form.advanced')}</h3>
          <p className="mt-1 text-xs text-muted-foreground">
            {t('routes.form.advancedHint')}
          </p>
        </div>
        <MonacoJsonEditor
          value={advancedJson}
          onChange={setAdvancedJson}
          height={320}
          ariaLabel="route advanced JSON"
        />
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
