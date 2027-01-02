/**
 * Wire types for a library model's stored companion files: its model card,
 * license documents and code. The backend owns discovery, backfill and
 * verification and declares these replies (`get_model_documents`,
 * `backfill_model_companion_files`, `backfill_library_companion_files`);
 * preload decodes each against the generated declaration.
 */
export type {
  CardMediaReport,
  CardMediaSettingsOutcome,
  CompanionBackfillFile,
  CompanionBackfillModelReport,
  CompanionBackfillOutcome,
  CompanionBackfillReason,
  CompanionBackfillReport,
  CompanionMetadataChange,
  CompanionMetadataChangeKind,
  CompanionRevisionBinding,
  ModelCardAsset,
  ModelCodeFile,
  ModelDocument,
  ModelDocumentsResponse,
  ModelPreparedFilesResponse,
  PreparedFileSet,
  PreparedFilesPlan,
  PreparedFilesRefusal,
  PreparedFilesRefusalCode,
  RemovePreparedFilesResponse,
} from '@pumas/desktop-contract';
