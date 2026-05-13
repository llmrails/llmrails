import { useState } from 'react';
import { useTranslation } from 'react-i18next';

import { Field, FormActions } from '@/components/governance/form-shell';
import { MultiSelectChips } from '@/components/governance/multi-select-chips';
import { Input } from '@/components/ui/input';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import type { Team } from '@/lib/api/types';
import { usersQ } from '@/lib/queries/governance';

interface TeamFormProps {
  initial?: Team;
  onSubmit: (value: Team) => void | Promise<void>;
  onCancel: () => void;
  submitLabel: string;
  isPending: boolean;
  error?: string;
  nameLocked?: boolean;
}

export function TeamForm({
  initial,
  onSubmit,
  onCancel,
  submitLabel,
  isPending,
  error,
  nameLocked,
}: TeamFormProps) {
  const { t } = useTranslation();
  const [name, setName] = useState(initial?.name ?? '');
  const [owner, setOwner] = useState(initial?.owner_user_id ?? '');
  const [members, setMembers] = useState<string[]>(initial?.members ?? []);
  const [clientError, setClientError] = useState<string>();

  const users = usersQ.useList();
  const userOptions = (users.data?.list ?? []).map((u) => ({
    id: u.key.replace('/users/', ''),
    label: `${u.value.name} <${u.value.email}>`,
  }));

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setClientError(undefined);
    const trimmedName = name.trim();
    if (!trimmedName) {
      setClientError(t('teams.form.nameRequired'));
      return;
    }
    void onSubmit({
      name: trimmedName,
      owner_user_id: owner.trim() || undefined,
      members: members.length ? members : undefined,
    });
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-5">
      <section className="space-y-4 rounded-xl border bg-card p-5">
        <h3 className="text-sm font-semibold">{t('teams.form.basics')}</h3>
        <div className="grid gap-4 md:grid-cols-2">
          <Field label={t('teams.form.name')}>
            <Input
              required
              disabled={nameLocked}
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="platform-team"
            />
          </Field>
          <Field label={t('teams.form.owner')}>
            <Select
              value={owner || '__none__'}
              onValueChange={(v) => setOwner(v === '__none__' ? '' : v)}
            >
              <SelectTrigger>
                <SelectValue placeholder={t('teams.form.ownerPlaceholder')} />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="__none__">—</SelectItem>
                {userOptions.map((u) => (
                  <SelectItem key={u.id} value={u.id}>
                    {u.label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Field>
        </div>
      </section>
      <section className="space-y-3 rounded-xl border bg-card p-5">
        <div>
          <h3 className="text-sm font-semibold">{t('teams.form.members')}</h3>
          <p className="mt-1 text-xs text-muted-foreground">
            {t('teams.form.membersHint')}
          </p>
        </div>
        <MultiSelectChips
          value={members}
          onChange={setMembers}
          options={userOptions}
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
