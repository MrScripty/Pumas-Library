import type { ConnectorState, ConnectorUsage } from '@pumas/desktop-contract';

/**
 * Words for backend connector facts. Pure presentation: every reason shown
 * is the backend's own; nothing here decides what is allowed. A code this
 * build has no words for is shown as the backend sent it.
 */

const PAUSE_TEXT: Record<string, string> = {
  owner_active: 'You are using this machine, so sharing waits until your own requests finish',
};

/** The source build's stages (`BuildStage` in pumas-app-manager). */
const STAGE_TEXT: Record<string, string> = {
  detect_tools: 'Checking git and Go',
  resolve_ref: 'Finding the latest commit',
  fetch: 'Fetching the source',
  check_go: 'Checking the Go version',
  build: 'Building',
  install: 'Installing',
};

/** What a network's operator receives (`network.discloses` in the connector manifest). */
const DISCLOSURE_TEXT: Record<string, string> = {
  box_name: 'This box’s name',
  engine_name_version: 'Engine name and version',
  model_names_capabilities: 'Model names and what they can do',
  per_call_counts_timings: 'Call counts and timings',
};

const ENDPOINT_TEXT: Record<string, string> = {
  chat: 'Chat',
  images: 'Images',
  speech: 'Speech',
  transcriptions: 'Transcription',
  videos: 'Video',
};

/** `snake_case` as a sentence: the words for a code this build does not know. */
function codeWords(code: string): string {
  const words = code.replace(/_/g, ' ').trim();
  return words ? words.charAt(0).toUpperCase() + words.slice(1) : code;
}

export function stageText(stage: string): string {
  return STAGE_TEXT[stage] ?? codeWords(stage);
}

export function disclosureText(code: string): string {
  return DISCLOSURE_TEXT[code] ?? codeWords(code);
}

export function endpointText(endpoint: string): string {
  return ENDPOINT_TEXT[endpoint] ?? codeWords(endpoint);
}

/** A build's progress bar: the share of stages done, and the stage that runs. */
export function buildProgress(install: { stage: string; step: number; steps: number }): {
  percent: number | null;
  text: string;
  valueText: string;
} {
  const words = stageText(install.stage);
  if (!(install.steps > 0) || !(install.step > 0)) {
    return { percent: null, text: words, valueText: words };
  }
  const percent = Math.max(0, Math.min(100, Math.round(((install.step - 1) / install.steps) * 100)));
  return {
    percent,
    text: `${words} · ${install.step} of ${install.steps}`,
    valueText: `${words}, step ${install.step} of ${install.steps}`,
  };
}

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
    case 'reconnecting':
      return {
        title: 'Reconnecting',
        detail: state.retry_in_ms != null ? `Next try in ${seconds(state.retry_in_ms)}` : null,
      };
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

/** "3 calls, 120 in / 450 out tokens". */
export function usageText(usage: ConnectorUsage): string {
  const calls = callTotal(usage);
  return `${formatCount(calls)} ${calls === 1 ? 'call' : 'calls'}, ${formatCount(usage.tokens_in)} in / ${formatCount(usage.tokens_out)} out tokens`;
}
