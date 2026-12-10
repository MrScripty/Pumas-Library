import {
  ArrowRight,
  AudioWaveform,
  Box,
  Eye,
  Image,
  ListOrdered,
  MessageSquareText,
  ScanEye,
  Shapes,
  Signpost,
  Tag,
  Type,
  Video,
  Waypoints,
  type LucideIcon,
} from 'lucide-react';
import { modalityLabel, modelCategoryLabel } from '../../utils/modelCategories';
import { Tooltip } from '../ui';

/**
 * Symbols for the categories and modalities the catalog reports. These are
 * presentation only: a category or modality the backend adds later renders
 * with the generic symbol and its own name, never as an error.
 */
const CATEGORY_ICONS: Record<string, LucideIcon> = {
  llm: MessageSquareText,
  vlm: ScanEye,
  decision: Signpost,
  embedding: Waypoints,
  reranker: ListOrdered,
  diffusion: Image,
  video: Video,
  audio: AudioWaveform,
  vision: Eye,
};

const MODALITY_ICONS: Record<string, LucideIcon> = {
  text: Type,
  image: Image,
  audio: AudioWaveform,
  video: Video,
  embedding: Waypoints,
  decision: Tag,
  score: ListOrdered,
  '3d': Box,
};

export function categoryIcon(category: string): LucideIcon {
  return CATEGORY_ICONS[category] ?? Shapes;
}

/** Short singular label for chips and tooltips. */
export function categoryShortLabel(category: string): string {
  return modelCategoryLabel(category);
}

export function KindIcon({ category }: { category: string }) {
  const Icon = categoryIcon(category);
  const label = modelCategoryLabel(category);
  return (
    <span className="kind" role="img" aria-label={label} title={label}>
      <Icon className="i sm" aria-hidden="true" />
    </span>
  );
}

function ModalityStack({ modalities }: { modalities: readonly string[] }) {
  const shown = modalities.slice(0, 2);
  return (
    <span className="plus">
      {shown.map((modality) => {
        const Icon = MODALITY_ICONS[modality] ?? Shapes;
        return <Icon key={modality} className="i xs" aria-hidden="true" />;
      })}
      {modalities.length > 2 && <span className="more">+{modalities.length - 2}</span>}
    </span>
  );
}

/** "Takes text, images; gives text" as two small symbol stacks. */
export function Modalities({
  inputs,
  outputs,
}: {
  inputs: readonly string[];
  outputs: readonly string[];
}) {
  if (inputs.length === 0 && outputs.length === 0) {
    return <span className="mods" />;
  }
  const describe = (list: readonly string[]) =>
    list.length ? list.map((item) => modalityLabel(item).toLowerCase()).join(', ') : 'unknown';
  const text = `Takes ${describe(inputs)}, gives ${describe(outputs)}`;
  // The cell itself is the row's grid item; the tooltip's wrapper sits
  // inside it, so hiding the column hides the whole cell in every row.
  return (
    <span className="mods">
      <Tooltip content={text}>
        <span className="mods-icons" role="img" aria-label={text} tabIndex={-1}>
          <ModalityStack modalities={inputs} />
          <span className="to">
            <ArrowRight className="i xs" aria-hidden="true" />
          </span>
          <ModalityStack modalities={outputs} />
        </span>
      </Tooltip>
    </span>
  );
}
