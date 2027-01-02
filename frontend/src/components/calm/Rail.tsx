import { ChartNoAxesColumn, Cloud, CloudDownload, KeyRound, LibraryBig, ListOrdered, Share2 } from 'lucide-react';
import { Tooltip } from '../ui';
import { EngineGlyph } from './EngineGlyph';
import { engineMemory, engineStateText, type Engine } from './engines';
import { placeOf, type CalmView } from './navigation';

interface RailProps {
  view: CalmView;
  engines: readonly Engine[];
  ramTotalBytes: number | null;
  vramTotalBytes: number | null;
  showEngines: boolean;
  /** The places about serving models, which the library-only build does not have. */
  showServing?: boolean;
  onNavigate: (view: CalmView) => void;
}

function share(bytes: number, total: number | null): number {
  return total && total > 0 ? bytes / total : 0;
}

/** Places, then one glyph per registered engine. */
export function Rail({ view, engines, ramTotalBytes, vramTotalBytes, showEngines, showServing = false, onNavigate }: RailProps) {
  const place = (target: CalmView, label: string, icon: React.ReactNode) => {
    const current = placeOf(view) === target.kind;
    return (
      <Tooltip content={label} position="right">
        <button
          type="button"
          className="rail-btn"
          aria-label={label}
          aria-current={current ? 'page' : undefined}
          onClick={() => onNavigate(target)}
        >
          {icon}
        </button>
      </Tooltip>
    );
  };

  return (
    <nav className="rail" aria-label="Places">
      {place({ kind: 'library' }, 'Library', <LibraryBig className="i lg" aria-hidden="true" />)}
      {place({ kind: 'discover' }, 'Find models', <CloudDownload className="i lg" aria-hidden="true" />)}
      {showServing && place({ kind: 'cloud' }, 'Cloud models', <Cloud className="i lg" aria-hidden="true" />)}
      {showServing && place({ kind: 'access' }, 'Access', <KeyRound className="i lg" aria-hidden="true" />)}
      {showServing && place({ kind: 'requests' }, 'Requests', <ListOrdered className="i lg" aria-hidden="true" />)}
      {showServing && place({ kind: 'usage' }, 'Usage', <ChartNoAxesColumn className="i lg" aria-hidden="true" />)}
      {showServing && place({ kind: 'sharing' }, 'Sharing', <Share2 className="i lg" aria-hidden="true" />)}
      {showEngines && engines.length > 0 && <span className="rail-sep" role="separator" />}
      {showEngines &&
        engines.map((engine) => {
          const label = `${engine.name}: ${engineStateText(engine)}`;
          const memory = engineMemory(engine);
          const current = view.kind === 'engine' && view.provider === engine.provider;
          return (
            <Tooltip key={engine.provider} content={label} position="right">
              <button
                type="button"
                className="rail-btn"
                aria-label={label}
                aria-current={current ? 'page' : undefined}
                onClick={() => onNavigate({ kind: 'engine', provider: engine.provider })}
              >
                <EngineGlyph
                  provider={engine.provider}
                  iconSrc={engine.iconSrc}
                  label={engine.name}
                  state={engine.state}
                  pip={engine.pip}
                  ramShare={share(memory.ramBytes, ramTotalBytes)}
                  vramShare={share(memory.vramBytes, vramTotalBytes)}
                />
              </button>
            </Tooltip>
          );
        })}
    </nav>
  );
}
