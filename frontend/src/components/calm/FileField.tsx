import { useState, type ChangeEvent } from 'react';
import { formatBytes } from '../../utils/formatters';
import { bytesToBase64, type FileInput } from './tryOperation';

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

/** A file input that reads the chosen file for a request. */
export function FileField({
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
      setError(cause instanceof Error ? cause.message : String(cause));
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
