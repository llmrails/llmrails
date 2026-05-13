import { Plus, Trash2 } from 'lucide-react';
import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';

import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import type { Prompt, PromptVariable } from '@/lib/api/types';

interface PromptFormProps {
  initial?: Prompt;
  onSubmit: (value: Prompt) => void | Promise<void>;
  onCancel: () => void;
  submitLabel: string;
  isPending: boolean;
  error?: string;
  nameLocked?: boolean;
}

export function PromptForm({
  initial,
  onSubmit,
  onCancel,
  submitLabel,
  isPending,
  error,
  nameLocked,
}: PromptFormProps) {
  const { t } = useTranslation();
  const [name, setName] = useState(initial?.name ?? '');
  const [body, setBody] = useState(initial?.body ?? '');
  const [description, setDescription] = useState(initial?.description ?? '');
  const [tagsText, setTagsText] = useState((initial?.tags ?? []).join(', '));
  const [variables, setVariables] = useState<PromptVariable[]>(
    initial?.variables ?? [],
  );
  const [clientError, setClientError] = useState<string>();

  const detectedVars = useMemo(() => {
    const set = new Set<string>();
    const re = /\{\{\s*([a-zA-Z_][a-zA-Z0-9_]*)\s*\}\}/g;
    let m: RegExpExecArray | null;
    while ((m = re.exec(body)) !== null) set.add(m[1]);
    return Array.from(set).sort();
  }, [body]);

  const undeclaredVars = detectedVars.filter(
    (n) => !variables.some((v) => v.name === n),
  );

  function updateVar(idx: number, patch: Partial<PromptVariable>) {
    setVariables((curr) =>
      curr.map((v, i) => (i === idx ? { ...v, ...patch } : v)),
    );
  }
  function addVar(name = '') {
    setVariables((curr) => [...curr, { name }]);
  }
  function removeVar(idx: number) {
    setVariables((curr) => curr.filter((_, i) => i !== idx));
  }

  function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setClientError(undefined);
    const trimmedName = name.trim();
    const trimmedBody = body.trim();
    if (!trimmedName) {
      setClientError(t('prompts.form.nameRequired'));
      return;
    }
    if (!/^[a-zA-Z0-9_.\-]+$/.test(trimmedName)) {
      setClientError(t('prompts.form.nameInvalid'));
      return;
    }
    if (!trimmedBody) {
      setClientError(t('prompts.form.bodyRequired'));
      return;
    }
    const tags = tagsText
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
    const validVars = variables
      .map((v) => ({
        name: v.name.trim(),
        ...(v.description && v.description.trim()
          ? { description: v.description.trim() }
          : {}),
        ...(v.required ? { required: true } : {}),
        ...(v.default && v.default.length > 0 ? { default: v.default } : {}),
      }))
      .filter((v) => v.name);

    void onSubmit({
      name: trimmedName,
      body: trimmedBody,
      ...(description.trim() ? { description: description.trim() } : {}),
      ...(tags.length ? { tags } : {}),
      ...(validVars.length ? { variables: validVars } : {}),
    });
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-5">
      <section className="space-y-4 rounded-xl border bg-card p-5">
        <h3 className="text-sm font-semibold">{t('prompts.form.basics')}</h3>
        <div className="grid gap-4 md:grid-cols-2">
          <Field label={t('prompts.form.name')}>
            <Input
              required
              disabled={nameLocked}
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="summarise-article"
            />
          </Field>
          <Field label={t('prompts.form.tags')}>
            <Input
              value={tagsText}
              onChange={(e) => setTagsText(e.target.value)}
              placeholder="translation, i18n"
            />
          </Field>
        </div>
        <Field label={t('prompts.form.description')}>
          <Input
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            placeholder={t('prompts.form.descriptionPlaceholder')}
          />
        </Field>
      </section>

      <section className="space-y-3 rounded-xl border bg-card p-5">
        <div>
          <h3 className="text-sm font-semibold">{t('prompts.form.body')}</h3>
          <p className="mt-1 text-xs text-muted-foreground">
            {t('prompts.form.bodyHint')}
          </p>
        </div>
        <textarea
          value={body}
          onChange={(e) => setBody(e.target.value)}
          aria-label="prompt body"
          rows={14}
          spellCheck={false}
          className="w-full resize-y rounded-md border bg-background px-3 py-2 font-mono text-xs leading-relaxed focus:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          placeholder="You are a helpful assistant.&#10;&#10;Translate the following text into {{target_lang}}:&#10;&#10;{{text}}"
        />
        {detectedVars.length > 0 && (
          <p className="text-xs text-muted-foreground">
            {t('prompts.form.detected')}:{' '}
            {detectedVars.map((n) => (
              <code
                key={n}
                className={`ml-1 rounded bg-muted px-1 py-0.5 font-mono text-[10px] ${
                  undeclaredVars.includes(n) ? 'text-amber-600' : ''
                }`}
              >
                {`{{${n}}}`}
              </code>
            ))}
          </p>
        )}
      </section>

      <section className="space-y-3 rounded-xl border bg-card p-5">
        <div className="flex items-center justify-between">
          <h3 className="text-sm font-semibold">
            {t('prompts.form.variables')}
          </h3>
          <div className="flex items-center gap-2">
            {undeclaredVars.length > 0 && (
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={() =>
                  undeclaredVars.forEach((n) => addVar(n))
                }
              >
                {t('prompts.form.declareAll')}
              </Button>
            )}
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => addVar()}
            >
              <Plus className="mr-1 h-3.5 w-3.5" />
              {t('prompts.form.addVariable')}
            </Button>
          </div>
        </div>
        <p className="text-xs text-muted-foreground">
          {t('prompts.form.variablesHint')}
        </p>
        {variables.length === 0 ? (
          <p className="text-xs text-muted-foreground">
            {t('prompts.form.noVariables')}
          </p>
        ) : (
          <div className="space-y-2">
            {variables.map((v, idx) => (
              <div
                key={idx}
                className="grid grid-cols-1 gap-2 rounded-md border bg-background p-3 md:grid-cols-[1fr_2fr_auto_1fr_auto]"
              >
                <Input
                  placeholder="name"
                  value={v.name}
                  onChange={(e) => updateVar(idx, { name: e.target.value })}
                />
                <Input
                  placeholder={t('prompts.form.variableDesc')}
                  value={v.description ?? ''}
                  onChange={(e) =>
                    updateVar(idx, { description: e.target.value })
                  }
                />
                <label className="flex items-center gap-1 text-xs">
                  <input
                    type="checkbox"
                    checked={v.required ?? false}
                    onChange={(e) =>
                      updateVar(idx, { required: e.target.checked })
                    }
                  />
                  {t('prompts.form.required')}
                </label>
                <Input
                  placeholder={t('prompts.form.default')}
                  value={v.default ?? ''}
                  onChange={(e) => updateVar(idx, { default: e.target.value })}
                />
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  onClick={() => removeVar(idx)}
                >
                  <Trash2 className="h-4 w-4 text-destructive" />
                </Button>
              </div>
            ))}
          </div>
        )}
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
