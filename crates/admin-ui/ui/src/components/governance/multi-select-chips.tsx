import { X } from 'lucide-react';
import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';

import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';

interface MultiSelectChipsProps {
  value: string[];
  onChange: (next: string[]) => void;
  options?: Array<{ id: string; label: string }>;
  allowFree?: boolean;
  placeholder?: string;
  emptyText?: string;
}

export function MultiSelectChips({
  value,
  onChange,
  options,
  allowFree = false,
  placeholder,
  emptyText,
}: MultiSelectChipsProps) {
  const { t } = useTranslation();
  const [pending, setPending] = useState('');

  const available = useMemo(
    () => (options ?? []).filter((o) => !value.includes(o.id)),
    [options, value],
  );

  function addId(id: string) {
    const trimmed = id.trim();
    if (!trimmed || value.includes(trimmed)) return;
    onChange([...value, trimmed]);
  }
  function removeId(id: string) {
    onChange(value.filter((v) => v !== id));
  }

  return (
    <div className="space-y-2">
      <div className="flex flex-wrap gap-1.5 rounded-md border bg-background px-2 py-1.5 min-h-9">
        {value.length === 0 && (
          <span className="text-xs text-muted-foreground">
            {emptyText ?? t('governance.noneSelected')}
          </span>
        )}
        {value.map((id) => {
          const label = options?.find((o) => o.id === id)?.label ?? id;
          return (
            <span
              key={id}
              className="inline-flex items-center gap-1 rounded-md bg-muted px-2 py-0.5 text-xs"
            >
              <span>{label}</span>
              <button
                type="button"
                onClick={() => removeId(id)}
                className="text-muted-foreground hover:text-destructive"
                aria-label={t('common.delete')}
              >
                <X className="h-3 w-3" />
              </button>
            </span>
          );
        })}
      </div>
      <div className="flex items-center gap-2">
        {options && available.length > 0 && (
          <Select value="" onValueChange={(v) => v && addId(v)}>
            <SelectTrigger className="w-full">
              <SelectValue placeholder={placeholder ?? t('governance.addExisting')} />
            </SelectTrigger>
            <SelectContent>
              {available.map((o) => (
                <SelectItem key={o.id} value={o.id}>
                  {o.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        )}
        {allowFree && (
          <>
            <Input
              value={pending}
              onChange={(e) => setPending(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  addId(pending);
                  setPending('');
                }
              }}
              placeholder={placeholder ?? t('governance.addFree')}
              className="flex-1"
            />
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => {
                addId(pending);
                setPending('');
              }}
              disabled={!pending.trim()}
            >
              {t('common.add')}
            </Button>
          </>
        )}
      </div>
    </div>
  );
}
