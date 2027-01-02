import type { ConnectorInstallOption, ConnectorState, ConnectorUsage } from '@pumas/desktop-contract';
import { codeWords } from '../../../utils/codeWords';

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

/** Stages that mean something else when a ready-made program is installed. */
const DOWNLOAD_STAGE_TEXT: Record<string, string> = {
  resolve_ref: 'Finding the newest version',
  fetch: 'Downloading',
};

const TOOL_TEXT: Record<string, string> = { go: 'Go' };

/** What a network's operator receives (`network.discloses` in the connector manifest). */
const DISCLOSURE_TEXT: Record<string, string> = {
  box_name: 'This box’s name',
  computer_name: 'This computer’s name',
  hardware_chip_memory_gpu_os: 'Its hardware: chip, memory, GPU and OS',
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

/** An install stage in words; `source` is the kind of source the backend names. */
export function stageText(stage: string, source?: string | null): string {
  const ready = source === 'download' || source === 'release';
  return (ready ? DOWNLOAD_STAGE_TEXT[stage] : undefined) ?? STAGE_TEXT[stage] ?? codeWords(stage);
}

/** What an install option does, and the programs it needs here. */
export function installOptionText(option: ConnectorInstallOption): string {
  const does = option.kind === 'development'
    ? 'Builds it from source on this machine'
    : `Downloads the ready-made program from ${option.from}`;
  const needs = option.needs.map((tool) => TOOL_TEXT[tool] ?? tool).join(' and ');
  return needs ? `${does}. Needs ${needs}` : does;
}

export function disclosureText(code: string): string {
  return DISCLOSURE_TEXT[code] ?? codeWords(code);
}

export function endpointText(endpoint: string): string {
  return ENDPOINT_TEXT[endpoint] ?? codeWords(endpoint);
}

/** An install's progress bar: the share of stages done, and the stage that runs. */
export function buildProgress(install: { stage: string; step: number; steps: number; source?: string | null }): {
  percent: number | null;
  text: string;
  valueText: string;
} {
  const words = stageText(install.stage, install.source);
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
