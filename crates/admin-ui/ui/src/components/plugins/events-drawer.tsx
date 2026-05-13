import { Activity, RefreshCw } from 'lucide-react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from '@/components/ui/sheet';
import { usePluginEvents } from '@/lib/queries/plugins';
import type { PluginEvent, PluginOutcome } from '@/lib/api/types';

interface EventsDrawerProps {
  pluginId: string | null;
  pluginName?: string;
  onClose: () => void;
}

const OK_OUTCOMES: PluginOutcome[] = ['ok', 'mutate'];
const REJECT_OUTCOMES: PluginOutcome[] = ['reject'];

function outcomeBadge(outcome: PluginOutcome) {
  if (OK_OUTCOMES.includes(outcome)) {
    return (
      <Badge className="bg-emerald-100 text-emerald-800 hover:bg-emerald-100 dark:bg-emerald-900/40 dark:text-emerald-200">
        {outcome}
      </Badge>
    );
  }
  if (REJECT_OUTCOMES.includes(outcome)) {
    return (
      <Badge className="bg-amber-100 text-amber-900 hover:bg-amber-100 dark:bg-amber-900/40 dark:text-amber-200">
        {outcome}
      </Badge>
    );
  }
  return <Badge variant="destructive">{outcome}</Badge>;
}

function formatTime(ms: number) {
  const d = new Date(ms);
  return d.toLocaleTimeString();
}

export function PluginEventsDrawer({
  pluginId,
  pluginName,
  onClose,
}: EventsDrawerProps) {
  const open = pluginId !== null;
  const { data, isFetching, refetch } = usePluginEvents(
    pluginId ?? undefined,
    open,
  );
  const events: PluginEvent[] = data?.events ?? [];

  return (
    <Sheet open={open} onOpenChange={(o) => !o && onClose()}>
      <SheetContent side="right" className="w-[480px] sm:max-w-[480px]">
        <SheetHeader>
          <SheetTitle className="flex items-center gap-2">
            <Activity className="h-4 w-4 text-muted-foreground" />
            Recent invocations
          </SheetTitle>
          <SheetDescription>
            Last {events.length} events for{' '}
            <span className="font-mono">{pluginName ?? pluginId}</span>.
            Auto-refreshes every 5 s.
          </SheetDescription>
        </SheetHeader>

        <div className="flex items-center justify-end px-4 py-2">
          <Button
            variant="ghost"
            size="sm"
            onClick={() => refetch()}
            disabled={isFetching}
          >
            <RefreshCw
              className={`mr-1.5 h-3.5 w-3.5 ${isFetching ? 'animate-spin' : ''}`}
            />
            Refresh
          </Button>
        </div>

        <div className="flex-1 overflow-auto px-4 pb-6">
          {events.length === 0 ? (
            <p className="rounded-md border border-dashed p-6 text-center text-xs text-muted-foreground">
              No invocations recorded yet. Send a request through the proxy to
              see events appear here.
            </p>
          ) : (
            <table className="w-full text-xs">
              <thead>
                <tr className="border-b text-left uppercase tracking-wide text-muted-foreground">
                  <th className="py-2 font-medium">Time</th>
                  <th className="px-2 py-2 font-medium">Outcome</th>
                  <th className="px-2 py-2 text-right font-medium">µs</th>
                  <th className="px-2 py-2 font-medium">Message</th>
                </tr>
              </thead>
              <tbody>
                {events.map((e, i) => (
                  <tr key={`${e.at_ms}-${i}`} className="border-b">
                    <td className="py-1.5 font-mono">{formatTime(e.at_ms)}</td>
                    <td className="px-2 py-1.5">{outcomeBadge(e.outcome)}</td>
                    <td className="px-2 py-1.5 text-right font-mono">
                      {e.elapsed_us.toLocaleString()}
                    </td>
                    <td className="px-2 py-1.5 text-muted-foreground">
                      {e.message ?? '—'}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </SheetContent>
    </Sheet>
  );
}
