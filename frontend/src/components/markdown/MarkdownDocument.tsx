/**
 * The one Markdown renderer: model cards, Markdown licenses and user notes.
 *
 * The text is untrusted. It is parsed as GitHub-flavoured Markdown with raw
 * HTML, reduced to `documentSchema`, and turned into React elements; no HTML
 * string ever reaches the page. Nothing loads from the web: an image, video
 * or audio file is shown only from the copy stored with the model, or, for an
 * image written into the text as a `data:` address, from the text. Web links
 * open in the system browser, and section links scroll inside the document.
 */
import { memo, useMemo, useRef, type MouseEvent, type ReactNode, type RefObject } from 'react';
import Markdown, { defaultUrlTransform, type Components, type UrlTransform } from 'react-markdown';
import rehypeRaw from 'rehype-raw';
import rehypeSanitize from 'rehype-sanitize';
import rehypeSlug from 'rehype-slug';
import remarkGfm from 'remark-gfm';
import type { Element } from 'hast';
import type { ModelCardAsset } from '../../types/api';
import { ExternalLink } from '../ui/ExternalLink';
import { isExternalHttpUrl } from '../ui/openExternalUrl';
import { documentAssets } from './documentAssets';
import { DocumentMedia } from './DocumentMedia';
import { limitDepth } from './limitDepth';
import { documentSchema, EMBEDDED_IMAGE } from './schema';

/** Put before every id in a document, so none can shadow one of the app's. */
const ID_PREFIX = 'user-content-';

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

function SectionLink({ section, container, title, children }: {
  section: string;
  container: RefObject<HTMLDivElement | null>;
  title: string | undefined;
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
  return <a href={`#${section}`} title={title} onClick={scroll}>{children}</a>;
}

function documentComponents(
  container: RefObject<HTMLDivElement | null>,
  modelId: string | undefined,
  assets: readonly ModelCardAsset[],
  unlisted: string,
): Components {
  const files = documentAssets(assets);
  const player = (node: Element | undefined, title: string | undefined, width?: string | number, height?: string | number) => {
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
    a: ({ href, title, children }) => {
      // A named anchor is a place to jump to, not a link.
      if (!href) return <span title={title}>{children}</span>;
      if (href.startsWith('#')) {
        return <SectionLink section={href.slice(1)} container={container} title={title}>{children}</SectionLink>;
      }
      if (isExternalHttpUrl(href)) return <ExternalLink href={href} title={title ?? href}>{children}</ExternalLink>;
      const file = files.link(href);
      if (file?.url) return <ExternalLink href={file.url} title={title ?? file.url}>{children}</ExternalLink>;
      return <span title={file?.missing?.message ?? href}>{children}</span>;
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
    table: ({ children, align, width }) => (
      <div className="markdown-table">
        <table align={align} width={width}>{children}</table>
      </div>
    ),
  };
}

const keepEmbeddedImages: UrlTransform = (url, key, node) => (
  key === 'src' && node.tagName === 'img' && EMBEDDED_IMAGE.test(url) ? url : defaultUrlTransform(url)
);

/**
 * Parse and build the elements, or null when the text nests too deep for the
 * parsers. `Markdown` is a plain function without hooks, called here so that
 * such a document cannot take the window down.
 */
function renderMarkdown(markdown: string, components: Components): ReactNode {
  try {
    return Markdown({
      children: markdown,
      components,
      urlTransform: keepEmbeddedImages,
      remarkPlugins: [remarkGfm],
      // Footnote ids get the prefix from the sanitizer, like all others.
      remarkRehypeOptions: { clobberPrefix: '' },
      rehypePlugins: [
        rehypeRaw,
        [rehypeSanitize, documentSchema],
        [rehypeSlug, { prefix: ID_PREFIX }],
        limitDepth,
      ],
    });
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
  const content = useMemo(
    () => renderMarkdown(markdown, documentComponents(container, modelId, assets, unlistedMedia)),
    [markdown, modelId, assets, unlistedMedia],
  );
  return (
    <div ref={container} className="markdown-document">
      {content ?? (
        <>
          <p role="status">This text is nested too deep to format, so it is shown as written.</p>
          <pre>{markdown}</pre>
        </>
      )}
    </div>
  );
});
