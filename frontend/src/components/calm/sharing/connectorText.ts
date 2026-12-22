import type { ConnectorState, ConnectorUsage } from '@pumas/desktop-contract';

/**
 * Words for backend connector facts. Pure presentation: every reason shown
 * is the backend's own; nothing here decides what is allowed.
 */

const PAUSE_TEXT: Record<string, string> = {
  owner_active: 'You are using this machine, so sharing waits until your own requests finish',
};

export function seconds(ms: number): string {
  const s = Math.max(1, Math.round(ms / 1000));
  return `${s} s`;
}

/** The state headline and, where the backend gives one, its reason. */
export function connectorStateText(state: ConnectorState): { title: string; detail: string | null } {
  switch (state.state) {
    case 'off':
      return { title: 'Off', detail: state.missing.map((blocker) => blocker.reason).join(' ') || null };
    case 'starting':
      return { title: 'Starting', detail: null };
    case 'awaiting_confirmation':
      return { title: 'Waiting for confirmation', detail: `Code ${state.confirm_code}, expires ${formatTime(state.expires_at)}` };
    case 'online':
      return { title: 'Online', detail: null };
    case 'paused':
      return { title: 'Paused', detail: PAUSE_TEXT[state.reason] ?? state.reason };
    case 'reconnecting': {
      const retry = state.retry_in_ms != null ? `Next try in ${seconds(state.retry_in_ms)}` : null;
      return { title: 'Reconnecting', detail: [state.reason, retry].filter(Boolean).join('. ') || null };
    }
    case 'stopping':
      return {
        title: 'Stopping',
        detail: state.waiting_on.length ? `Waiting on ${state.waiting_on.join(', ')}` : 'Finishing up',
      };
    case 'stopped':
      return { title: state.complete ? 'Stopped' : 'Stopped before calls finished', detail: state.reason };
    case 'failed':
      return { title: 'Failed', detail: state.reason };
  }
}

export function formatTime(iso: string): string {
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? iso : date.toLocaleString();
}

export function formatCount(n: number): string {
  return n.toLocaleString('en-US');
}

/** Calls as the backend counted them, one line per endpoint and outcome. */
export function usageLines(usage: ConnectorUsage): string[] {
  return usage.calls.map((call) => `${call.endpoint} ${call.outcome}: ${formatCount(call.count)}`);
}

export function callTotal(usage: ConnectorUsage): number {
  return usage.calls.reduce((sum, call) => sum + call.count, 0);
}
