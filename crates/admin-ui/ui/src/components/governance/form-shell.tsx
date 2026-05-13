import { X } from 'lucide-react';
import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Button } from '@/components/ui/button';

interface FormShellProps {
  title: string;
  heading: string;
  onClose: () => void;
  children: ReactNode;
}

export function FormShell({ title, heading, onClose, children }: FormShellProps) {
  const { t } = useTranslation();

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <h1 className="flex-1 text-xl font-semibold">{title}</h1>
        <Button
          variant="ghost"
          size="icon"
          onClick={onClose}
          aria-label={t('common.close')}
        >
          <X className="h-5 w-5" />
        </Button>
      </PageHeader>
      <div className="flex-1 overflow-auto bg-muted/20 p-5">
        <div className="mx-auto max-w-3xl space-y-6">
          <h2 className="text-base font-semibold">{heading}</h2>
          {children}
        </div>
      </div>
    </div>
  );
}

interface FormErrorAndActionsProps {
  clientError?: string;
  serverError?: string;
  isPending: boolean;
  submitLabel: string;
  onCancel: () => void;
}

export function FormActions({
  clientError,
  serverError,
  isPending,
  submitLabel,
  onCancel,
}: FormErrorAndActionsProps) {
  const { t } = useTranslation();
  const message = clientError ?? serverError;
  return (
    <>
      {message && (
        <p className="rounded-md bg-destructive/10 px-3 py-2 text-sm text-destructive">
          {message}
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
    </>
  );
}

interface FieldProps {
  label: string;
  children: ReactNode;
  hint?: string;
}

export function Field({ label, children, hint }: FieldProps) {
  return (
    <div className="space-y-1.5">
      <label className="text-xs font-medium text-muted-foreground">
        {label}
      </label>
      {children}
      {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
    </div>
  );
}
