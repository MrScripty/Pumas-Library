import { formatBytes } from '../utils/formatters';
import { leftoverBytes, useS3Leftovers } from '../hooks/useS3Leftovers';

interface S3LeftoverNoticeProps {
  /** The list is read again when this changes. */
  refreshKey: string;
  onReview: () => void;
}

/** Says in the library that unfinished S3 imports still take up space. */
export function S3LeftoverNotice({ refreshKey, onReview }: S3LeftoverNoticeProps) {
  const { leftovers } = useS3Leftovers(refreshKey);
  const bytes = leftoverBytes(leftovers);
  if (bytes === 0) return null;
  return (
    <div className="message warn">
      <span role="status">
        {leftovers.length === 1 ? 'An unfinished S3 import' : 'Unfinished S3 imports'} left {formatBytes(bytes)} on this
        computer.
      </span>
      <span className="msg-actions">
        <button type="button" className="btn quiet" onClick={onReview}>
          Review files
        </button>
      </span>
    </div>
  );
}
