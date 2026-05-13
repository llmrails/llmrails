import { useState } from 'react';
import { useTranslation } from 'react-i18next';

import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import type { PricingOverride } from '@/lib/api/types';

interface PricingFormProps {
  initial?: PricingOverride;
  onSubmit: (value: PricingOverride) => void | Promise<void>;
  onCancel: () => void;
  submitLabel: string;
  isPending: boolean;
  error?: string;
  modelLocked?: boolean;
}

export function PricingForm({
  initial,
  onSubmit,
  onCancel,
  submitLabel,
  isPending,
  error,
  modelLocked,
}: PricingFormProps) {
  const { t } = useTranslation();
  const [model, setModel] = useState(initial?.model ?? '');
  const [inputRate, setInputRate] = useState(
    initial ? String(initial.input_per_1m_usd) : '',
  );
  const [outputRate, setOutputRate] = useState(
    initial ? String(initial.output_per_1m_usd) : '',
  );
  const [cacheRead, setCacheRead] = useState(
    initial?.cache_read_per_1m_usd != null
      ? String(initial.cache_read_per_1m_usd)
      : '',
  );
  const [cacheWrite, setCacheWrite] = useState(
    initial?.cache_write_per_1m_usd != null
      ? String(initial.cache_write_per_1m_usd)
      : '',
  );
  const [description, setDescription] = useState(initial?.description ?? '');
  const [clientError, setClientError] = useState<string>();

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setClientError(undefined);
    const trimmed = model.trim();
    if (!trimmed) {
      setClientError(t('pricing.form.modelRequired'));
      return;
    }
    const inp = Number(inputRate);
    const out = Number(outputRate);
    if (!Number.isFinite(inp) || inp < 0) {
      setClientError(t('pricing.form.inputInvalid'));
      return;
    }
    if (!Number.isFinite(out) || out < 0) {
      setClientError(t('pricing.form.outputInvalid'));
      return;
    }
    const cr = cacheRead.trim() ? Number(cacheRead) : undefined;
    const cw = cacheWrite.trim() ? Number(cacheWrite) : undefined;
    if (cr !== undefined && (!Number.isFinite(cr) || cr < 0)) {
      setClientError(t('pricing.form.cacheInvalid'));
      return;
    }
    if (cw !== undefined && (!Number.isFinite(cw) || cw < 0)) {
      setClientError(t('pricing.form.cacheInvalid'));
      return;
    }
    void onSubmit({
      model: trimmed,
      input_per_1m_usd: inp,
      output_per_1m_usd: out,
      ...(cr !== undefined ? { cache_read_per_1m_usd: cr } : {}),
      ...(cw !== undefined ? { cache_write_per_1m_usd: cw } : {}),
      ...(description.trim() ? { description: description.trim() } : {}),
    });
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-5">
      <section className="space-y-4 rounded-xl border bg-card p-5">
        <h3 className="text-sm font-semibold">{t('pricing.form.basics')}</h3>
        <div className="grid gap-4 md:grid-cols-2">
          <Field
            label={t('pricing.form.model')}
            hint={t('pricing.form.modelHint')}
          >
            <Input
              required
              disabled={modelLocked}
              value={model}
              onChange={(e) => setModel(e.target.value)}
              placeholder="my-self-hosted-llama"
            />
          </Field>
          <Field label={t('pricing.form.description')}>
            <Input
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              placeholder={t('pricing.form.descriptionPlaceholder')}
            />
          </Field>
        </div>
      </section>

      <section className="space-y-4 rounded-xl border bg-card p-5">
        <div>
          <h3 className="text-sm font-semibold">{t('pricing.form.rates')}</h3>
          <p className="mt-1 text-xs text-muted-foreground">
            {t('pricing.form.ratesHint')}
          </p>
        </div>
        <div className="grid gap-4 md:grid-cols-2">
          <Field label={t('pricing.form.inputRate')}>
            <Input
              required
              type="number"
              step="0.001"
              min="0"
              value={inputRate}
              onChange={(e) => setInputRate(e.target.value)}
              placeholder="0.150"
            />
          </Field>
          <Field label={t('pricing.form.outputRate')}>
            <Input
              required
              type="number"
              step="0.001"
              min="0"
              value={outputRate}
              onChange={(e) => setOutputRate(e.target.value)}
              placeholder="0.600"
            />
          </Field>
          <Field
            label={t('pricing.form.cacheReadRate')}
            hint={t('pricing.form.cacheReadHint')}
          >
            <Input
              type="number"
              step="0.001"
              min="0"
              value={cacheRead}
              onChange={(e) => setCacheRead(e.target.value)}
              placeholder={t('pricing.form.cacheDefault')}
            />
          </Field>
          <Field
            label={t('pricing.form.cacheWriteRate')}
            hint={t('pricing.form.cacheWriteHint')}
          >
            <Input
              type="number"
              step="0.001"
              min="0"
              value={cacheWrite}
              onChange={(e) => setCacheWrite(e.target.value)}
              placeholder={t('pricing.form.cacheDefault')}
            />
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
  hint,
}: {
  label: string;
  children: React.ReactNode;
  hint?: string;
}) {
  return (
    <div className="space-y-1.5">
      <Label className="text-xs font-medium text-muted-foreground">
        {label}
      </Label>
      {children}
      {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
    </div>
  );
}
