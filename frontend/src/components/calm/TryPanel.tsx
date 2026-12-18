import { useCallback, useEffect, useMemo, useRef, useState, type ChangeEvent } from 'react';
import { ChevronRight, Download, FlaskConical, LoaderCircle, Play, TriangleAlert } from 'lucide-react';
import { api, isAPIAvailable } from '../../api/adapter';
import {
  artifactUrl,
  decodeModelCapabilities,
  decodeOperationReply,
  decodeSaveArtifactOutcome,
  type ArtifactRef,
  type CapabilityDescriptor,
  type OperationResult,
} from '../../api/modelOperations';
import { formatBytes } from '../../utils/formatters';
import {
  CAPABILITY_LABELS,
  acceptsModality,
  base64ToBytes,
  boundHint,
  boundValues,
  buildRequest,
  bytesToBase64,
  emptyDraft,
  isRequiredOption,
  isTryCapability,
  numericOptions,
  optionLabel,
  pcmToWav,
  type FileInput,
  type TryCapability,
  type TryDraft,
} from './tryOperation';

interface TryPanelProps {
  /** The served alias callers put in `model`. */
  model: string;
  /** The exact serving profile. */
  profile: string;
}

type CapabilitiesState =
  | { status: 'loading' }
  | { status: 'failed'; message: string }
  | { status: 'ready'; maxRequestBytes: number; usable: CapabilityDescriptor[]; unavailable: CapabilityDescriptor[] };

type RunState =
  | { status: 'idle' }
  | { status: 'running' }
  | { status: 'refused'; code: string; message: string }
  | { status: 'done'; result: OperationResult };

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function readBytes(file: File): Promise<Uint8Array> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(new Uint8Array(reader.result as ArrayBuffer));
    reader.onerror = () => reject(new Error(`${file.name} could not be read`));
    reader.readAsArrayBuffer(file);
  });
}

async function readFile(file: File): Promise<FileInput> {
  return { name: file.name, type: file.type, size: file.size, base64: bytesToBase64(await readBytes(file)) };
}

/** Why a capability is unavailable: the backend's words, with its code. */
function UnavailableReason({ descriptor }: { descriptor: CapabilityDescriptor }) {
  if (descriptor.availability.state !== 'unavailable') return null;
  const { reason, detail } = descriptor.availability;
  return (
    <span className="note">
      {detail ? `${detail.charAt(0).toUpperCase()}${detail.slice(1)}.` : reason}
      {detail && <span className="mono try-code"> {reason}</span>}
    </span>
  );
}

/** Save an artifact through the desktop's native save dialog. */
function SaveArtifact({ artifact, label }: { artifact: ArtifactRef; label: string }) {
  const [message, setMessage] = useState<string | null>(null);
  const save = async () => {
    setMessage(null);
    try {
      const outcome = decodeSaveArtifactOutcome(await api.save_generated_artifact(artifact.id, null));
      if (outcome.status === 'saved') setMessage(`Saved to ${outcome.path}`);
      else if (outcome.status === 'failed') setMessage(`Not saved: ${outcome.reason}`);
    } catch (cause) {
      setMessage(`Not saved: ${errorText(cause)}`);
    }
  };
  return (
    <div className="try-save">
      <button type="button" className="btn" onClick={() => void save()}>
        <Download className="i sm" aria-hidden="true" />
        {label}
      </button>
      {message && <span className="note" role="status">{message}</span>}
    </div>
  );
}

function AudioResult({ result }: { result: Extract<OperationResult, { kind: 'audio' }> }) {
  const url = useMemo(() => {
    const wav = pcmToWav(base64ToBytes(result.data_base64), {
      encoding: result.encoding,
      sampleRate: result.sample_rate_hz,
      channels: result.channels,
    });
    return URL.createObjectURL(new Blob([wav], { type: 'audio/wav' }));
  }, [result]);
  useEffect(() => () => URL.revokeObjectURL(url), [url]);
  const seconds = result.sample_rate_hz > 0 ? result.sample_count / result.sample_rate_hz : 0;
  return (
    <>
      {/* The spoken words are the text the user typed above; no caption track exists for generated speech. */}
      {/* eslint-disable-next-line jsx-a11y/media-has-caption */}
      <audio controls src={url} aria-label="Generated speech" style={{ width: '100%' }} />
      <p className="note">
        {seconds.toFixed(1)} s, {result.sample_rate_hz} Hz, {result.channels === 1 ? 'mono' : `${result.channels} channels`}, {result.encoding}
      </p>
    </>
  );
}

function ResultView({ result, inputs }: { result: OperationResult; inputs: string[] }) {
  switch (result.kind) {
    case 'text':
      return (
        <div>
          <span className="try-label">Transcript</span>
          <p className="try-text" aria-label="Transcript">{result.text || '(empty)'}</p>
        </div>
      );
    case 'audio':
      return <AudioResult result={result} />;
    case 'embeddings':
      return (
        <div>
          <span className="try-label">
            {result.vectors.length} {result.vectors.length === 1 ? 'vector' : 'vectors'} of {result.vectors[0]?.length ?? 0} dimensions
          </span>
          <ol className="try-list">
            {result.vectors.map((vector, index) => (
              <li key={index}>
                <span className="try-doc">{inputs[index] ?? `Input ${index + 1}`}</span>
                <span className="mono note">
                  [{vector.slice(0, 6).map((value) => value.toFixed(4)).join(', ')}
                  {vector.length > 6 ? ', …' : ''}]
                </span>
              </li>
            ))}
          </ol>
        </div>
      );
    case 'relevance_scores':
      return (
        <div>
          <span className="try-label">Most relevant first</span>
          <ol className="try-list">
            {result.results.map((entry) => (
              <li key={entry.index}>
                <span className="try-doc">{inputs[entry.index] ?? `Document ${entry.index + 1}`}</span>
                <span className="mono note">{entry.relevance_score.toFixed(4)}</span>
              </li>
            ))}
          </ol>
        </div>
      );
    case 'video':
      return (
        <div>
          {/* A generated clip has no caption track; its prompt is shown above, and a model that declares audio output adds its sound. */}
          {/* eslint-disable-next-line jsx-a11y/media-has-caption */}
          <video controls src={artifactUrl(result.artifact.id)} aria-label="Generated video" style={{ width: '100%', borderRadius: 8 }} />
          <p className="note">
            {result.width}×{result.height}, {result.frames} frames at {result.fps} fps, seed {result.seed}, {formatBytes(result.artifact.bytes)}
          </p>
          <SaveArtifact artifact={result.artifact} label="Save video" />
        </div>
      );
    case 'image':
      return (
        <div>
          <img src={`data:image/png;base64,${result.png_base64}`} alt={`Generated from the prompt, seed ${result.seed}`} style={{ width: '100%', borderRadius: 8 }} />
          <p className="note">seed {result.seed}</p>
        </div>
      );
    case 'mesh':
      return (
        <div>
          <span className="try-label">GLB mesh</span>
          <p className="note">
            {result.vertices.toLocaleString()} vertices, {result.faces.toLocaleString()} faces, seed {result.seed}, {formatBytes(result.artifact.bytes)}
          </p>
          <SaveArtifact artifact={result.artifact} label="Save GLB" />
        </div>
      );
  }
}

function FileField({
  label,
  hint,
  accept,
  file,
  onFile,
}: {
  label: string;
  hint: string;
  accept: string;
  file: FileInput | null;
  onFile: (file: FileInput | null) => void;
}) {
  const [error, setError] = useState<string | null>(null);
  const change = async (event: ChangeEvent<HTMLInputElement>) => {
    const chosen = event.target.files?.[0];
    setError(null);
    if (!chosen) {
      onFile(null);
      return;
    }
    try {
      onFile(await readFile(chosen));
    } catch (cause) {
      setError(errorText(cause));
    }
  };
  return (
    <label className="field">
      <span>
        {label}
        <small>{file ? `${file.name}, ${formatBytes(file.size)}` : hint}</small>
      </span>
      <input className="input" type="file" accept={accept} onChange={(event) => void change(event)} />
      {error && <span className="err">{error}</span>}
    </label>
  );
}

function CapabilityForm({
  descriptor,
  draft,
  onChange,
}: {
  descriptor: CapabilityDescriptor;
  draft: TryDraft;
  onChange: (patch: Partial<TryDraft>) => void;
}) {
  const capability = descriptor.capability as TryCapability;
  const setNumber = (option: string, value: string) => onChange({ numbers: { ...draft.numbers, [option]: value } });
  return (
    <div className="try-form">
      {capability === 'audio_transcription' && (
        <FileField
          label="Audio file"
          hint={descriptor.input_formats.includes('audio_file') ? 'Any format the host FFmpeg reads; WAV always works' : 'WAV'}
          accept="audio/*"
          file={draft.audio}
          onFile={(audio) => onChange({ audio })}
        />
      )}
      {(capability === 'speech_generation' || capability === 'video_generation' || capability === 'image_generation' || capability === 'rerank'
        || (capability === 'mesh_generation' && acceptsModality(descriptor, 'text'))) && (
        <label className="field">
          <span>{capability === 'rerank' ? 'Query' : capability === 'speech_generation' ? 'Text to speak' : 'Prompt'}</span>
          <textarea className="input" rows={capability === 'rerank' ? 1 : 3} value={draft.text} onChange={(event) => onChange({ text: event.target.value })} />
        </label>
      )}
      {(capability === 'rerank' || capability === 'text_embedding') && (
        <label className="field">
          <span>
            {capability === 'rerank' ? 'Documents' : 'Text'}
            <small>One per line</small>
          </span>
          <textarea className="input" rows={4} value={draft.lines} onChange={(event) => onChange({ lines: event.target.value })} />
        </label>
      )}
      {(capability === 'mesh_generation'
        || ((capability === 'video_generation' || capability === 'image_generation') && acceptsModality(descriptor, 'image'))) && (
        <FileField
          label={capability === 'mesh_generation' ? 'Image' : capability === 'image_generation' ? 'Image to edit' : 'Conditioning image'}
          hint={capability === 'mesh_generation' ? 'PNG or JPEG of the subject' : 'Optional PNG or JPEG'}
          accept="image/png,image/jpeg"
          file={draft.image}
          onFile={(image) => onChange({ image })}
        />
      )}
      {capability === 'speech_generation' && (
        <>
          <label className="field">
            <span>
              Voice<small>{descriptor.voices.length ? 'Voices this model offers' : 'This model offers only its default voice'}</small>
            </span>
            <select className="input" value={draft.voice} onChange={(event) => onChange({ voice: event.target.value })}>
              <option value="">Default voice</option>
              {descriptor.voices.map((voice) => (
                <option key={voice} value={voice}>
                  {voice}
                </option>
              ))}
            </select>
          </label>
          <label className="field">
            <span>Output format</span>
            <select className="input" value={draft.output} onChange={(event) => onChange({ output: event.target.value })}>
              {descriptor.output_formats.map((format) => (
                <option key={format} value={format}>
                  {format}
                </option>
              ))}
            </select>
          </label>
        </>
      )}
      {numericOptions(descriptor).map((bound) => {
        const values = boundValues(bound);
        const required = isRequiredOption(capability, bound.option);
        const id = `try-${descriptor.capability}-${bound.option}`;
        return (
          <label className="field" key={bound.option} htmlFor={id}>
            <span>
              {optionLabel(bound.option)}
              <small>
                {required ? 'Required. ' : ''}
                {boundHint(bound)}
              </small>
            </span>
            {values ? (
              <select id={id} className="input" value={draft.numbers[bound.option] ?? ''} onChange={(event) => setNumber(bound.option, event.target.value)}>
                {!required && <option value="">Runtime default</option>}
                {values.map((value) => (
                  <option key={value} value={String(value)}>
                    {value}
                  </option>
                ))}
              </select>
            ) : (
              <input
                id={id}
                className="input"
                inputMode="decimal"
                placeholder={
                  required
                    ? ''
                    : bound.default !== undefined
                      ? `Saved setting, else ${bound.default}`
                      : 'Saved setting, else runtime default'
                }
                value={draft.numbers[bound.option] ?? ''}
                onChange={(event) => setNumber(bound.option, event.target.value)}
              />
            )}
          </label>
        );
      })}
      {descriptor.option_choices.map((choice) => (
        <label className="field" key={choice.option}>
          <span>
            {optionLabel(choice.option)}
            <small>{choice.default ? `Default ${choice.default}` : 'Runtime default when not chosen'}</small>
          </span>
          <select
            className="input"
            value={draft.choices[choice.option] ?? ''}
            onChange={(event) => onChange({ choices: { ...draft.choices, [choice.option]: event.target.value } })}
          >
            <option value="">Default</option>
            {choice.values.map((value) => (
              <option key={value} value={value}>
                {value}
              </option>
            ))}
          </select>
        </label>
      ))}
    </div>
  );
}

/**
 * Try a served model: the inputs and options its capability descriptors
 * declare (`get_model_capabilities`), one `run_model_operation`, and the
 * result as text, scores, playable audio or video, or a saved GLB.
 */
export function TryPanel({ model, profile }: TryPanelProps) {
  const [capabilities, setCapabilities] = useState<CapabilitiesState>({ status: 'loading' });
  const [selected, setSelected] = useState<string | null>(null);
  const [draft, setDraft] = useState<TryDraft | null>(null);
  const [run, setRun] = useState<RunState>({ status: 'idle' });
  const [inputs, setInputs] = useState<string[]>([]);
  // Only the newest run of this panel may show its result.
  const generation = useRef(0);

  const load = useCallback(async () => {
    setCapabilities({ status: 'loading' });
    try {
      const decoded = decodeModelCapabilities(await api.get_model_capabilities(model, profile));
      if (decoded.ok === 'refused') {
        setCapabilities({ status: 'failed', message: decoded.failure.message });
      } else if (!decoded.ok) {
        setCapabilities({ status: 'failed', message: `The capabilities could not be read: ${decoded.message}` });
      } else {
        const offered = decoded.value.capabilities.filter((descriptor) => isTryCapability(descriptor.capability));
        setCapabilities({
          status: 'ready',
          maxRequestBytes: decoded.value.max_request_bytes,
          usable: offered.filter((descriptor) => descriptor.availability.state === 'available'),
          unavailable: offered.filter((descriptor) => descriptor.availability.state !== 'available'),
        });
      }
    } catch (cause) {
      setCapabilities({ status: 'failed', message: errorText(cause) });
    }
  }, [model, profile]);

  useEffect(() => {
    if (!isAPIAvailable()) return undefined;
    void load();
    return () => {
      generation.current += 1;
    };
  }, [load]);

  const usable = capabilities.status === 'ready' ? capabilities.usable : [];
  const descriptor = usable.find((entry) => entry.capability === selected) ?? usable[0];

  useEffect(() => {
    if (descriptor && descriptor.capability !== selected) setSelected(descriptor.capability);
  }, [descriptor, selected]);
  useEffect(() => {
    // A run started for another form must not show its result here.
    generation.current += 1;
    setDraft(descriptor ? emptyDraft(descriptor) : null);
    setRun({ status: 'idle' });
  }, [descriptor]);

  if (!isAPIAvailable()) return null;

  const submit = async () => {
    if (!descriptor || !draft) return;
    const built = buildRequest(descriptor, draft, { model, profile, requestId: `desktop-try-${crypto.randomUUID()}` });
    if (!built.ok) {
      setRun({ status: 'refused', code: 'missing_input', message: `${built.missing} is needed.` });
      return;
    }
    const current = ++generation.current;
    setInputs(
      descriptor.capability === 'rerank' || descriptor.capability === 'text_embedding'
        ? draft.lines.split('\n').map((line) => line.trim()).filter(Boolean)
        : []
    );
    setRun({ status: 'running' });
    try {
      const reply = decodeOperationReply(await api.run_model_operation(built.request));
      if (current !== generation.current) return;
      if (reply.ok === 'refused') setRun({ status: 'refused', code: reply.failure.code, message: reply.failure.message });
      else if (!reply.ok) setRun({ status: 'refused', code: 'invalid_reply', message: `The result could not be read: ${reply.message}` });
      else setRun({ status: 'done', result: reply.value });
    } catch (cause) {
      if (current === generation.current) setRun({ status: 'refused', code: 'transport', message: errorText(cause) });
    }
  };

  const unavailable = capabilities.status === 'ready' ? capabilities.unavailable : [];
  return (
    <section className="try" aria-labelledby={`try-${model}`}>
      <h3 id={`try-${model}`}>
        <FlaskConical className="i sm" aria-hidden="true" />
        Try it
      </h3>
      {capabilities.status === 'loading' && (
        <p className="note" role="status">
          <LoaderCircle className="i sm animate-spin" aria-hidden="true" /> Reading what this model takes…
        </p>
      )}
      {capabilities.status === 'failed' && (
        <p className="message error" role="alert">
          <TriangleAlert className="i sm" aria-hidden="true" />
          {capabilities.message}
        </p>
      )}
      {capabilities.status === 'ready' && usable.length === 0 && (
        <p className="note">This model has nothing the desktop can try here; apps can still use it through the Pumas API.</p>
      )}
      {usable.length > 1 && (
        <div className="seg-ctl" role="radiogroup" aria-label="What to try">
          {usable.map((entry) => (
            <label key={entry.capability} className="seg-option" data-checked={entry.capability === descriptor?.capability}>
              <input
                type="radio"
                className="sr"
                name={`try-capability-${model}`}
                checked={entry.capability === descriptor?.capability}
                onChange={() => setSelected(entry.capability)}
              />
              <span>{CAPABILITY_LABELS[entry.capability as TryCapability]}</span>
            </label>
          ))}
        </div>
      )}
      {usable.length === 1 && descriptor && <p className="note">{CAPABILITY_LABELS[descriptor.capability as TryCapability]}</p>}
      {descriptor && draft && (
        <>
          <CapabilityForm descriptor={descriptor} draft={draft} onChange={(patch) => setDraft((current) => (current ? { ...current, ...patch } : current))} />
          <div className="try-run">
            <button type="button" className="btn primary" disabled={run.status === 'running'} onClick={() => void submit()}>
              {run.status === 'running' ? <LoaderCircle className="i sm animate-spin" aria-hidden="true" /> : <Play className="i sm" aria-hidden="true" />}
              {run.status === 'running' ? 'Running' : 'Run'}
            </button>
            {run.status === 'running' && (
              <span className="note" role="status">
                {descriptor.capability === 'video_generation' || descriptor.capability === 'mesh_generation'
                  ? 'Generating. This can take several minutes.'
                  : 'Waiting for the model.'}
              </span>
            )}
          </div>
          {run.status === 'refused' && (
            <p className="message error" role="alert">
              <TriangleAlert className="i sm" aria-hidden="true" />
              <span>
                {run.message}
                {run.code !== 'missing_input' && run.code !== 'transport' && <span className="mono note"> ({run.code})</span>}
              </span>
            </p>
          )}
          {run.status === 'done' && (
            <div className="try-result" role="status" aria-label="Result">
              <ResultView result={run.result} inputs={inputs} />
            </div>
          )}
        </>
      )}
      {unavailable.length > 0 && (
        <details className="adv">
          <summary>
            <span className="chev">
              <ChevronRight className="i sm" aria-hidden="true" />
            </span>
            Not available for this model
          </summary>
          <ul className="try-unavailable">
            {unavailable.map((entry) => (
              <li key={entry.capability}>
                <span className="try-doc">{CAPABILITY_LABELS[entry.capability as TryCapability]}</span>
                <UnavailableReason descriptor={entry} />
              </li>
            ))}
          </ul>
        </details>
      )}
    </section>
  );
}
