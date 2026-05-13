import { useState } from 'react';
import { useTranslation } from 'react-i18next';

import { Field, FormActions } from '@/components/governance/form-shell';
import { Input } from '@/components/ui/input';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import type { User, UserStatus } from '@/lib/api/types';

interface UserFormProps {
  initial?: User;
  onSubmit: (value: User) => void | Promise<void>;
  onCancel: () => void;
  submitLabel: string;
  isPending: boolean;
  error?: string;
  emailLocked?: boolean;
}

export function UserForm({
  initial,
  onSubmit,
  onCancel,
  submitLabel,
  isPending,
  error,
  emailLocked,
}: UserFormProps) {
  const { t } = useTranslation();
  const [email, setEmail] = useState(initial?.email ?? '');
  const [name, setName] = useState(initial?.name ?? '');
  const [status, setStatus] = useState<UserStatus>(initial?.status ?? 'active');
  const [clientError, setClientError] = useState<string>();

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setClientError(undefined);
    const trimmedEmail = email.trim();
    const trimmedName = name.trim();
    if (!trimmedEmail || !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(trimmedEmail)) {
      setClientError(t('users.form.emailInvalid'));
      return;
    }
    if (!trimmedName) {
      setClientError(t('users.form.nameRequired'));
      return;
    }
    void onSubmit({ email: trimmedEmail, name: trimmedName, status });
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-5">
      <section className="space-y-4 rounded-xl border bg-card p-5">
        <h3 className="text-sm font-semibold">{t('users.form.basics')}</h3>
        <div className="grid gap-4 md:grid-cols-2">
          <Field label={t('users.form.email')}>
            <Input
              required
              type="email"
              disabled={emailLocked}
              value={email}
              onChange={(e) => setEmail(e.target.value)}
              placeholder="alice@example.com"
            />
          </Field>
          <Field label={t('users.form.name')}>
            <Input
              required
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </Field>
          <Field label={t('users.form.status')}>
            <Select
              value={status}
              onValueChange={(v) => setStatus(v as UserStatus)}
            >
              <SelectTrigger>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="active">active</SelectItem>
                <SelectItem value="disabled">disabled</SelectItem>
              </SelectContent>
            </Select>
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
