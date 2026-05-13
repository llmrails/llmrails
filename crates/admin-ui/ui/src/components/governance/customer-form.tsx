import { useState } from 'react';
import { useTranslation } from 'react-i18next';

import { Field, FormActions } from '@/components/governance/form-shell';
import { Input } from '@/components/ui/input';
import type { Customer } from '@/lib/api/types';

interface CustomerFormProps {
  initial?: Customer;
  onSubmit: (value: Customer) => void | Promise<void>;
  onCancel: () => void;
  submitLabel: string;
  isPending: boolean;
  error?: string;
  nameLocked?: boolean;
}

export function CustomerForm({
  initial,
  onSubmit,
  onCancel,
  submitLabel,
  isPending,
  error,
  nameLocked,
}: CustomerFormProps) {
  const { t } = useTranslation();
  const [name, setName] = useState(initial?.name ?? '');
  const [contactEmail, setContactEmail] = useState(initial?.contact_email ?? '');
  const [externalId, setExternalId] = useState(initial?.external_id ?? '');
  const [clientError, setClientError] = useState<string>();

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setClientError(undefined);
    const trimmedName = name.trim();
    if (!trimmedName) {
      setClientError(t('customers.form.nameRequired'));
      return;
    }
    const trimmedContact = contactEmail.trim();
    if (trimmedContact && !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(trimmedContact)) {
      setClientError(t('customers.form.emailInvalid'));
      return;
    }
    void onSubmit({
      name: trimmedName,
      contact_email: trimmedContact || undefined,
      external_id: externalId.trim() || undefined,
    });
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-5">
      <section className="space-y-4 rounded-xl border bg-card p-5">
        <h3 className="text-sm font-semibold">{t('customers.form.basics')}</h3>
        <div className="grid gap-4 md:grid-cols-2">
          <Field label={t('customers.form.name')}>
            <Input
              required
              disabled={nameLocked}
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="acme-corp"
            />
          </Field>
          <Field label={t('customers.form.contactEmail')}>
            <Input
              type="email"
              value={contactEmail}
              onChange={(e) => setContactEmail(e.target.value)}
              placeholder="billing@acme.com"
            />
          </Field>
          <Field
            label={t('customers.form.externalId')}
            hint={t('customers.form.externalIdHint')}
          >
            <Input
              value={externalId}
              onChange={(e) => setExternalId(e.target.value)}
              placeholder="cust_12345"
            />
          </Field>
        </div>
      </section>
      <FormActions
        clientError={clientError}
        serverError={error}
        isPending={isPending}
        submitLabel={submitLabel}
        onCancel={onCancel}
      />
    </form>
  );
}
