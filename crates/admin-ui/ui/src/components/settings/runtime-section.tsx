import type { ReactNode } from 'react';

import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';

export interface NumberFieldProps {
  label: string;
  hint?: string;
  value: number;
  onChange: (next: number) => void;
  min?: number;
  max?: number;
  step?: number;
  disabled?: boolean;
}

export function NumberField({
  label,
  hint,
  value,
  onChange,
  min,
  max,
  step,
  disabled,
}: NumberFieldProps) {
  return (
    <div className="space-y-1.5">
      <Label className="text-xs font-medium text-muted-foreground">
        {label}
      </Label>
      <Input
        type="number"
        value={value}
        min={min}
        max={max}
        step={step}
        disabled={disabled}
        onChange={(e) => {
          const v = Number(e.target.value);
          if (Number.isFinite(v)) onChange(v);
        }}
      />
      {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
    </div>
  );
}

interface SectionProps {
  title: string;
  children: ReactNode;
  badge?: ReactNode;
}

export function Section({ title, children, badge }: SectionProps) {
  return (
    <section className="rounded-xl border bg-card">
      <header className="flex items-center justify-between border-b px-4 py-3">
        <h2 className="text-sm font-semibold">{title}</h2>
        {badge}
      </header>
      <div className="space-y-4 p-5">{children}</div>
    </section>
  );
}

interface ReadOnlyRowProps {
  label: string;
  value: ReactNode;
  hint?: string;
}

export function ReadOnlyRow({ label, value, hint }: ReadOnlyRowProps) {
  return (
    <div className="flex items-start gap-4">
      <span className="w-40 shrink-0 text-xs text-muted-foreground">
        {label}
      </span>
      <div className="flex-1">
        <span className="font-mono text-xs">{value}</span>
        {hint && (
          <p className="mt-0.5 text-xs text-muted-foreground">{hint}</p>
        )}
      </div>
    </div>
  );
}
