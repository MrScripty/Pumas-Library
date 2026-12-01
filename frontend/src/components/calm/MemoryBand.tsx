import { Activity, Gpu, MemoryStick } from 'lucide-react';
import type { SystemResources } from '../../types/apps';
import type { ServedModelStatus } from '../../types/api-serving';
import { hueStyle } from './EngineGlyph';
import { servedMemoryPool, type MemoryPool } from './engines';
import { formatGb } from './format';

/** What a run being configured would add, from `get_model_run_options`. */
export interface MemoryPreview {
  provider: string;
  modelName: string;
  ramBytes: number;
  vramBytes: number;
}

interface MemoryBandProps {
  resources: SystemResources | undefined;
  served: readonly ServedModelStatus[];
  engineNames: ReadonlyMap<string, string>;
  modelNames: ReadonlyMap<string, string>;
  preview: MemoryPreview | null;
  onFocusModel: (modelId: string) => void;
}

interface MeterProps {
  pool: MemoryPool;
  label: string;
  description: string;
  icon: React.ReactNode;
  usedBytes: number;
  totalBytes: number;
  served: readonly ServedModelStatus[];
  engineNames: ReadonlyMap<string, string>;
  modelNames: ReadonlyMap<string, string>;
  previewBytes: number;
  previewProvider: string | null;
  previewName: string | null;
  onFocusModel: (modelId: string) => void;
}

const percent = (bytes: number, total: number) => `${Math.max(0, (bytes / total) * 100)}%`;

function Meter({
  pool,
  label,
  description,
  icon,
  usedBytes,
  totalBytes,
  served,
  engineNames,
  modelNames,
  previewBytes,
  previewProvider,
  previewName,
  onFocusModel,
}: MeterProps) {
  const segments = served.filter((row) => servedMemoryPool(row) === pool);
  const attributed = segments.reduce((sum, row) => sum + (row.memory_bytes ?? 0), 0);
  const other = Math.max(0, usedBytes - attributed);
  const over = usedBytes + previewBytes > totalBytes;
  const shown = usedBytes + previewBytes;

  return (
    <div className="meter">
      <span className="m-label" title={description}>
        {icon}
        {label}
      </span>
      <div
        className={`bar${over ? ' over' : ''}`}
        role="group"
        aria-label={`${description}: ${formatGb(usedBytes)} of ${formatGb(totalBytes)} used${
          previewBytes > 0
            ? `, ${previewName ?? 'this model'} would add ${formatGb(previewBytes)}${over ? ' and does not fit' : ''}`
            : ''
        }`}
      >
        <span className="seg other" style={{ width: percent(other, totalBytes) }} />
        {segments.map((row) => {
          const name = modelNames.get(row.model_id) ?? row.model_alias ?? row.model_id;
          const engine = engineNames.get(row.provider) ?? row.provider;
          const text = `${name} on ${engine}: ${formatGb(row.memory_bytes ?? 0)}`;
          // A plain title keeps the button a direct child of the bar, so its
          // percentage width is measured against the bar.
          return (
            <button
              key={`${row.provider}:${row.profile_id}:${row.model_id}`}
              type="button"
              className="seg"
              title={text}
              style={{ ...hueStyle(row.provider), width: percent(row.memory_bytes ?? 0, totalBytes) }}
              aria-label={`${text}. Show in library`}
              onClick={() => onFocusModel(row.model_id)}
            />
          );
        })}
        {previewBytes > 0 && previewProvider && (
          <span
            className="seg ghost"
            style={{
              ...hueStyle(previewProvider),
              width: percent(Math.min(previewBytes, Math.max(0, totalBytes - usedBytes)) || totalBytes * 0.012, totalBytes),
            }}
          />
        )}
      </div>
      <span className="m-val">
        <b>{(shown / 1024 ** 3).toFixed(1)}</b> / {formatGb(totalBytes)}
      </span>
    </div>
  );
}

/**
 * The peripheral horizon: system and GPU memory, one segment per loaded
 * model that reports its memory, in its engine's colour. Memory the system
 * reports in use but no model claims is "other". A run being configured
 * shows as a hatched preview, outlined in red when it would not fit.
 */
export function MemoryBand({ resources, served, engineNames, modelNames, preview, onFocusModel }: MemoryBandProps) {
  if (!resources) {
    return (
      <footer className="band" aria-label="Memory">
        <span className="note">Waiting for the first memory sample.</span>
      </footer>
    );
  }
  const ramTotal = resources.ram.total;
  const ramUsed = (ramTotal * resources.ram.usage) / 100;
  const vramTotal = resources.gpu.memory_total;
  const vramUsed = resources.gpu.memory;

  return (
    <footer className="band" aria-label="Memory">
      {ramTotal > 0 ? (
        <Meter
          pool="ram"
          label="RAM"
          description="System memory"
          icon={<MemoryStick className="i sm" aria-hidden="true" />}
          usedBytes={ramUsed}
          totalBytes={ramTotal}
          served={served}
          engineNames={engineNames}
          modelNames={modelNames}
          previewBytes={preview?.ramBytes ?? 0}
          previewProvider={preview?.provider ?? null}
          previewName={preview?.modelName ?? null}
          onFocusModel={onFocusModel}
        />
      ) : (
        <span className="note">System memory is not reported.</span>
      )}
      {vramTotal > 0 ? (
        <Meter
          pool="vram"
          label="VRAM"
          description="GPU memory"
          icon={<Gpu className="i sm" aria-hidden="true" />}
          usedBytes={vramUsed}
          totalBytes={vramTotal}
          served={served}
          engineNames={engineNames}
          modelNames={modelNames}
          previewBytes={preview?.vramBytes ?? 0}
          previewProvider={preview?.provider ?? null}
          previewName={preview?.modelName ?? null}
          onFocusModel={onFocusModel}
        />
      ) : (
        <span className="note">No GPU memory reported.</span>
      )}
      <span className="gpu-load" aria-label={`GPU ${Math.round(resources.gpu.usage)} percent busy, CPU ${Math.round(resources.cpu.usage)} percent busy`}>
        <Activity className="i sm" aria-hidden="true" />
        <b>{Math.round(resources.gpu.usage)}%</b> GPU <b>{Math.round(resources.cpu.usage)}%</b> CPU
      </span>
    </footer>
  );
}
