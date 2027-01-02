/**
 * The HTML a rendered document may contain. Cards and notes are untrusted:
 * everything not listed here is removed after the Markdown and its raw HTML
 * are parsed and before anything reaches the page.
 *
 * The base is the element list GitHub renders. Forms, frames, scripts,
 * styles, inline SVG, `class`, `style` and event attributes are not on it.
 */
import { defaultSchema, type Options as Schema } from 'rehype-sanitize';

/** Elements whose text is code or markup, never prose: dropped whole. */
const REMOVED_WITH_CONTENT = [
  'script', 'style', 'iframe', 'object', 'embed', 'noscript', 'template', 'title', 'textarea', 'select', 'svg', 'math',
];

/** Put before every id in a document, so none can shadow one of the app's. */
export const ID_PREFIX = 'user-content-';

/**
 * A picture written into the document itself: it loads nothing. An SVG is
 * not one of these; the backend checks and serves it like a stored file.
 * Links to `data:` stay forbidden.
 */
export const EMBEDDED_IMAGE = /^data:image\/(?:png|jpe?g|gif|webp|avif|bmp|x-icon|vnd\.microsoft\.icon)[;,]/i;

export const documentSchema: Schema = {
  ...defaultSchema,
  strip: REMOVED_WITH_CONTENT,
  tagNames: [
    ...(defaultSchema.tagNames ?? []),
    'audio', 'center', 'figcaption', 'figure', 'mark', 'small', 'u', 'video',
  ],
  attributes: {
    ...defaultSchema.attributes,
    img: ['src'],
    // Only as a disabled task-list checkbox.
    input: [...(defaultSchema.attributes?.['input'] ?? []), 'checked'],
    source: ['src'],
    audio: ['src'],
    video: ['src', 'poster'],
    '*': [
      'align', 'alt', 'colSpan', 'dir', 'height', 'id', 'lang', 'name', 'open', 'reversed', 'rowSpan', 'scope',
      'start', 'title', 'vAlign', 'value', 'width',
    ],
  },
  protocols: {
    href: ['http', 'https', 'mailto'],
    // `data:` only reaches the page as an image: see `EMBEDDED_IMAGE`.
    src: ['http', 'https', 'data'],
    poster: ['http', 'https'],
    cite: ['http', 'https'],
  },
};
