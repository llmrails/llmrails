import { useState } from 'react';
import { useTranslation } from 'react-i18next';

import { Field, FormActions } from '@/components/governance/form-shell';
import { MultiSelectChips } from '@/components/governance/multi-select-chips';
import { Input } from '@/components/ui/input';
import { customersQ } from '@/lib/queries/governance';
import type { BusinessUnit } from '@/lib/api/types';

interface BusinessUnitFormProps {
  initial?: BusinessUnit;
  onSubmit: (value: BusinessUnit) => void | Promise<void>;
  onCancel: () => void;
  submitLabel: string;
  isPending: boolean;
  error?: string;
  nameLocked?: boolean;
}

export function BusinessUnitForm({
  initial,
  onSubmit,
  onCancel,
  submitLabel,
  isPending,
  error,
  nameLocked,
}: BusinessUnitFormProps) {
  const { t } = useTranslation();
  const [name, setName] = useState(initial?.name ?? '');
  const [customerIds, setCustomerIds] = useState<string[]>(
    initial?.customer_ids ?? [],
  );
  const [clientError, setClientError] = useState<string>();
  const customers = customersQ.useList();
  const options = (customers.data?.list ?? []).map((c) => ({
    id: c.key.replace('/customers/', ''),
    label: c.value.name,
  }));

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setClientError(undefined);
    const trimmedName = name.trim();
    if (!trimmedName) {
      setClientError(t('businessUnits.form.nameRequired'));
      return;
    }
    void onSubmit({
      name: trimmedName,
      customer_ids: customerIds.length ? customerIds : undefined,
    });
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-5">
      <section className="space-y-4 rounded-xl border bg-card p-5">
        <h3 className="text-sm font-semibold">
          {t('businessUnits.form.basics')}
        </h3>
        <Field label={t('businessUnits.form.name')}>
          <Input
            required
            disabled={nameLocked}
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="emea-sales"
          />
        </Field>
      </section>
      <section className="space-y-3 rounded-xl border bg-card p-5">
        <div>
          <h3 className="text-sm font-semibold">
            {t('businessUnits.form.customers')}
          </h3>
          <p className="mt-1 text-xs text-muted-foreground">
            {t('businessUnits.form.customersHint')}
          </p>
        </div>
        <MultiSelectChips
          value={customerIds}
          onChange={setCustomerIds}
          options={options}
        />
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
