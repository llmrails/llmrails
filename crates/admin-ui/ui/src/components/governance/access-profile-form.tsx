import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';

import { Field, FormActions } from '@/components/governance/form-shell';
import { Input } from '@/components/ui/input';
import {
  type AccessProfile,
  PERMISSION_ACTIONS,
  PERMISSION_RESOURCES,
  type Permission,
  type PermissionAction,
  type PermissionResource,
} from '@/lib/api/types';

interface AccessProfileFormProps {
  initial?: AccessProfile;
  onSubmit: (value: AccessProfile) => void | Promise<void>;
  onCancel: () => void;
  submitLabel: string;
  isPending: boolean;
  error?: string;
  nameLocked?: boolean;
}

type Matrix = Record<PermissionResource, Record<PermissionAction, boolean>>;

function emptyMatrix(): Matrix {
  const m = {} as Matrix;
  for (const r of PERMISSION_RESOURCES) {
    m[r] = {} as Record<PermissionAction, boolean>;
    for (const a of PERMISSION_ACTIONS) m[r][a] = false;
  }
  return m;
}

function permissionsToMatrix(perms: Permission[]): Matrix {
  const m = emptyMatrix();
  for (const p of perms) {
    if (!PERMISSION_RESOURCES.includes(p.resource)) continue;
    for (const a of p.actions) {
      if (PERMISSION_ACTIONS.includes(a)) m[p.resource][a] = true;
    }
  }
  return m;
}

function matrixToPermissions(m: Matrix): Permission[] {
  const out: Permission[] = [];
  for (const r of PERMISSION_RESOURCES) {
    const actions = PERMISSION_ACTIONS.filter((a) => m[r][a]);
    if (actions.length) out.push({ resource: r, actions });
  }
  return out;
}

export function AccessProfileForm({
  initial,
  onSubmit,
  onCancel,
  submitLabel,
  isPending,
  error,
  nameLocked,
}: AccessProfileFormProps) {
  const { t } = useTranslation();
  const [name, setName] = useState(initial?.name ?? '');
  const initialMatrix = useMemo(
    () => permissionsToMatrix(initial?.permissions ?? []),
    [initial],
  );
  const [matrix, setMatrix] = useState<Matrix>(initialMatrix);
  const [clientError, setClientError] = useState<string>();

  function toggle(r: PermissionResource, a: PermissionAction) {
    setMatrix((curr) => ({
      ...curr,
      [r]: { ...curr[r], [a]: !curr[r][a] },
    }));
  }

  function setRow(r: PermissionResource, value: boolean) {
    setMatrix((curr) => {
      const row = { ...curr[r] };
      for (const a of PERMISSION_ACTIONS) row[a] = value;
      return { ...curr, [r]: row };
    });
  }

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setClientError(undefined);
    const trimmedName = name.trim();
    if (!trimmedName) {
      setClientError(t('accessProfiles.form.nameRequired'));
      return;
    }
    const permissions = matrixToPermissions(matrix);
    if (permissions.length === 0) {
      setClientError(t('accessProfiles.form.permissionsRequired'));
      return;
    }
    void onSubmit({ name: trimmedName, permissions });
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-5">
      <section className="space-y-4 rounded-xl border bg-card p-5">
        <h3 className="text-sm font-semibold">
          {t('accessProfiles.form.basics')}
        </h3>
        <Field label={t('accessProfiles.form.name')}>
          <Input
            required
            disabled={nameLocked}
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="readonly-analyst"
          />
        </Field>
      </section>
      <section className="space-y-3 rounded-xl border bg-card p-5">
        <div>
          <h3 className="text-sm font-semibold">
            {t('accessProfiles.form.permissions')}
          </h3>
          <p className="mt-1 text-xs text-muted-foreground">
            {t('accessProfiles.form.permissionsHint')}
          </p>
        </div>
        <div className="overflow-x-auto">
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                <th className="px-2 py-2 font-medium">
                  {t('accessProfiles.form.resource')}
                </th>
                {PERMISSION_ACTIONS.map((a) => (
                  <th
                    key={a}
                    className="w-20 px-2 py-2 text-center font-medium"
                  >
                    {t(`accessProfiles.form.${a}`)}
                  </th>
                ))}
                <th className="w-12 px-2 py-2 text-center" />
              </tr>
            </thead>
            <tbody>
              {PERMISSION_RESOURCES.map((r) => {
                const row = matrix[r];
                const allOn = PERMISSION_ACTIONS.every((a) => row[a]);
                const allOff = PERMISSION_ACTIONS.every((a) => !row[a]);
                return (
                  <tr key={r} className="border-b hover:bg-muted/40">
                    <td className="px-2 py-2 font-mono text-xs">{r}</td>
                    {PERMISSION_ACTIONS.map((a) => (
                      <td key={a} className="px-2 py-2 text-center">
                        <input
                          type="checkbox"
                          checked={row[a]}
                          onChange={() => toggle(r, a)}
                          aria-label={`${r}.${a}`}
                          className="h-4 w-4 cursor-pointer"
                        />
                      </td>
                    ))}
                    <td className="px-2 py-2 text-center">
                      <button
                        type="button"
                        onClick={() => setRow(r, !allOn)}
                        className="text-xs text-muted-foreground hover:text-foreground"
                      >
                        {allOff ? 'all' : allOn ? 'none' : 'all'}
                      </button>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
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
