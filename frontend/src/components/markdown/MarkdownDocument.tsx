/**
 * The one Markdown renderer: model cards, Markdown licenses and user notes.
 *
 * The text is untrusted. A worker parses it as GitHub-flavoured Markdown with raw
 * HTML, reduced to `documentSchema`, and turned into React elements; no HTML
 * string ever reaches the page. Nothing loads from the web: an image, video
 * or audio file is shown only from the copy stored with the model, or, for an
 * image written into the text as a `data:` address, from the text. Web links
 * open in the system browser, and section links scroll inside the document.
 */
import { memo, useMemo, useRef, type JSX, type MouseEvent, type ReactNode, type RefObject } from 'react';
import { Fragment, jsx, jsxs } from 'react/jsx-runtime';
import type { Element } from 'hast';
import { toJsxRuntime } from 'hast-util-to-jsx-runtime';
import type { ModelCardAsset } from '../../types/api';
import { ExternalLink } from '../ui/ExternalLink';
import { isExternalHttpUrl } from '../ui/openExternalUrl';
import { documentAssets } from './documentAssets';
import { DocumentMedia } from './DocumentMedia';
import type { ParsedDocument } from './parseDocument';
import { EMBEDDED_IMAGE, ID_PREFIX } from './schema';
import { useParsedDocument } from './useParsedDocument';

const NO_ASSETS: readonly ModelCardAsset[] = [];

interface MarkdownDocumentProps {
  markdown: string;
  /** The library model whose stored files the document may show. */
  modelId?: string;
  /** What the backend knows about each file the document refers to. */
  assets?: readonly ModelCardAsset[];
  /** Why an embedded file the backend does not list is not shown. */
  unlistedMedia?: string;
}

/** What draws each element that is not drawn as it is. */
type Components = {
  [Name in keyof JSX.IntrinsicElements]?: (props: JSX.IntrinsicElements[Name] & { node?: Element }) => ReactNode;
};

function textAttribute(value: unknown): string | undefined {
  return typeof value === 'string' && value !== '' ? value : undefined;
}

/** The addresses a `<video>` or `<audio>` offers, in order. */
function mediaSources(node: Element | undefined): string[] {
  const own = textAttribute(node?.properties['src']);
  const listed = (node?.children ?? []).flatMap((child) => {
    const source = child.type === 'element' && child.tagName === 'source'
      ? textAttribute(child.properties['src'])
      : undefined;
    return source ? [source] : [];
  });
  return own ? [own, ...listed] : listed;
}

function SectionLink({ section, container, id, title, describedBy, label, children }: {
  section: string;
  container: RefObject<HTMLDivElement | null>;
  id: string | undefined;
  title: string | undefined;
  describedBy: string | undefined;
  label: string | undefined;
  children: ReactNode;
}) {
  const scroll = (event: MouseEvent<HTMLAnchorElement>) => {
    event.preventDefault();
    let name = section;
    try {
      name = decodeURIComponent(section);
    } catch {
      // Not percent-encoded: use it as written.
    }
    const ids = [name, name.toLowerCase()].map((id) => `${ID_PREFIX}${id}`);
    const element = [...container.current?.querySelectorAll<HTMLElement>('[id], [name]') ?? []]
      .find((candidate) => ids.includes(candidate.id) || ids.includes(candidate.getAttribute('name') ?? ''));
    if (!element) return;
    // Keyboard and screen-reader position follows the jump.
    if (!element.hasAttribute('tabindex')) element.tabIndex = -1;
    element.focus({ preventScroll: true });
    element.scrollIntoView({ block: 'start' });
  };
  return (
    <a
      href={`#${section}`}
      id={id}
      title={title}
      aria-describedby={describedBy}
      aria-label={label}
      onClick={scroll}
    >
      {children}
    </a>
  );
}

function documentComponents(
  container: RefObject<HTMLDivElement | null>,
  modelId: string | undefined,
  assets: readonly ModelCardAsset[],
  unlisted: string,
): Components {
  const files = documentAssets(assets);
  const player = (
    node: Element | undefined,
    title: string | undefined,
    width?: string | number,
    height?: string | number,
  ) => {
    const candidates = mediaSources(node).map(files.media);
    const poster = textAttribute(node?.properties['poster']);
    return (
      <DocumentMedia
        asset={candidates.find((asset) => asset?.kind === 'stored' && !asset.missing) ?? candidates[0]}
        modelId={modelId}
        label={title ?? ''}
        title={title}
        width={width}
        height={height}
        poster={poster ? files.media(poster) : undefined}
        unlisted={unlisted}
      />
    );
  };
  return {
    a: ({ node, href, id, title, children, 'aria-describedby': describedBy, 'aria-label': label }) => {
      const anchor = id ?? textAttribute(node?.properties['name']);
      if (href?.startsWith('#')) {
        return (
          <SectionLink
            section={href.slice(1)}
            container={container}
            id={anchor}
            title={title}
            describedBy={describedBy}
            label={label}
          >
            {children}
          </SectionLink>
        );
      }
      const file = href && !isExternalHttpUrl(href) ? files.link(href) : undefined;
      const address = href && isExternalHttpUrl(href) ? href : file?.url;
      const content = address
        ? <ExternalLink href={address} title={title ?? address}>{children}</ExternalLink>
        : children;
      // Other links may lead here, also to an anchor without an address.
      return address && !anchor
        ? content
        : <span id={anchor} title={address ? undefined : title ?? file?.missing?.message ?? href}>{content}</span>;
    },
    img: ({ src, alt, title, width, height }) => (typeof src === 'string' && EMBEDDED_IMAGE.test(src) ? (
      <img src={src} alt={alt ?? ''} title={title} width={width} height={height} />
    ) : (
      <DocumentMedia
        asset={typeof src === 'string' ? files.media(src) : undefined}
        modelId={modelId}
        label={alt ?? ''}
        title={title}
        width={width}
        height={height}
        unlisted={unlisted}
      />
    )),
    video: ({ node, title, width, height }) => player(node, title, width, height),
    audio: ({ node, title }) => player(node, title),
    // Read by the player above; `picture` falls back to its image.
    source: () => null,
    picture: ({ children }) => <>{children}</>,
    table: ({ children, id, align, width }) => (
      <div className="markdown-table">
        <table id={id} align={align} width={width}>{children}</table>
      </div>
    ),
  };
}

/** The page elements of a parsed document, or null when they nest too deep. */
function documentElements(parsed: ParsedDocument, components: Components): ReactNode {
  if ('refusal' in parsed) return null;
  try {
    // Its return type names a global `JSX` that React 19 no longer declares.
    return toJsxRuntime(parsed.tree, {
      Fragment, jsx, jsxs, components, passKeys: true, passNode: true,
    }) as ReactNode;
  } catch {
    return null;
  }
}

export const MarkdownDocument = memo(function MarkdownDocument({
  markdown,
  modelId,
  assets = NO_ASSETS,
  unlistedMedia = 'This address cannot be shown',
}: MarkdownDocumentProps) {
  const container = useRef<HTMLDivElement>(null);
  const parsed = useParsedDocument(markdown);
  const content = useMemo(
    () => parsed && documentElements(parsed, documentComponents(container, modelId, assets, unlistedMedia)),
    [parsed, modelId, assets, unlistedMedia],
  );
  if (!parsed) return <p role="status" className="markdown-pending">Formatting the text...</p>;
  return (
    <div ref={container} className="markdown-document">
      {content ?? (
        <>
          <p role="status">
            {'refusal' in parsed ? parsed.refusal : 'This text could not be formatted, so it is shown as written.'}
          </p>
          <pre>{markdown}</pre>
        </>
      )}
    </div>
  );
});
