interface ProgressTrackProps {
  /** Names the bar for assistive technology, such as "llama.cpp b1234 install". */
  label: string;
  /** Whole percent done, or null while the share done is unknown. */
  percent: number | null;
  /** Short text beside the bar. */
  text: string;
  /** The full state for assistive technology and the tooltip. */
  valueText: string;
}

/**
 * The bar an install shows while it runs: runtime installs in the Downloads
 * list and a connector's build. Without a known share it is an empty track
 * with its text; it never guesses a percentage.
 */
export function ProgressTrack({ label, percent, text, valueText }: ProgressTrackProps) {
  return (
    <div className="prog" title={valueText}>
      <div
        className="track"
        role="progressbar"
        aria-label={label}
        aria-valuemin={percent === null ? undefined : 0}
        aria-valuemax={percent === null ? undefined : 100}
        aria-valuenow={percent ?? undefined}
        aria-valuetext={valueText}
      >
        {percent !== null && <div className="fill" style={{ width: `${percent}%` }} />}
      </div>
      <span className="txt">{text}</span>
    </div>
  );
}
