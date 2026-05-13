import { useState } from 'react';
import { useTranslation } from 'react-i18next';

import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { WEBHOOK_EVENTS, type Webhook, type WebhookEvent } from '@/lib/api/types';

interface WebhookFormProps {
  initial?: Webhook;
  onSubmit: (value: Webhook) => void | Promise<void>;
  onCancel: () => void;
  submitLabel: string;
  isPending: boolean;
  error?: string;
}

export function WebhookForm({
  initial,
  onSubmit,
  onCancel,
  submitLabel,
  isPending,
  error,
}: WebhookFormProps) {
  const { t } = useTranslation();
  const [name, setName] = useState(initial?.name ?? '');
  const [url, setUrl] = useState(initial?.url ?? '');
  const [secret, setSecret] = useState(initial?.secret ?? '');
  const [events, setEvents] = useState<Set<WebhookEvent>>(
    new Set(initial?.events ?? []),
  );
  const [clientError, setClientError] = useState<string>();

  function toggle(e: WebhookEvent) {
    setEvents((curr) => {
      const next = new Set(curr);
      if (next.has(e)) next.delete(e);
      else next.add(e);
      return next;
    });
  }

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setClientError(undefined);
    const trimmedName = name.trim();
    const trimmedUrl = url.trim();
    if (!trimmedName) {
      setClientError(t('webhooks.form.nameRequired'));
      return;
    }
    if (!/^https?:\/\//i.test(trimmedUrl)) {
      setClientError(t('webhooks.form.urlInvalid'));
      return;
    }
    if (events.size === 0) {
      setClientError(t('webhooks.form.eventsRequired'));
      return;
    }
    void onSubmit({
      name: trimmedName,
      url: trimmedUrl,
      events: Array.from(events),
      ...(secret.trim() ? { secret: secret.trim() } : {}),
    });
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-5">
      <section className="space-y-4 rounded-xl border bg-card p-5">
        <h3 className="text-sm font-semibold">{t('webhooks.form.basics')}</h3>
        <div className="grid gap-4 md:grid-cols-2">
          <Field label={t('webhooks.form.name')}>
            <Input
              required
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </Field>
          <Field label={t('webhooks.form.url')}>
            <Input
              required
              type="url"
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              placeholder="https://hooks.example.com/llmrails"
            />
          </Field>
          <Field label={t('webhooks.form.secret')}>
            <Input
              type="password"
              value={secret}
              onChange={(e) => setSecret(e.target.value)}
              placeholder={t('webhooks.form.secretPlaceholder')}
            />
          </Field>
        </div>
      </section>

      <section className="space-y-3 rounded-xl border bg-card p-5">
        <h3 className="text-sm font-semibold">{t('webhooks.form.events')}</h3>
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
          {WEBHOOK_EVENTS.map((e) => (
            <label
              key={e}
              className="flex cursor-pointer items-center gap-2 rounded-md border p-2 hover:bg-muted/40"
            >
              <Checkbox
                checked={events.has(e)}
                onCheckedChange={() => toggle(e)}
              />
              <span className="font-mono text-xs">{e}</span>
            </label>
          ))}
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
