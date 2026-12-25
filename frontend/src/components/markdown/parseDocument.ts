/**
 * Parsing of a document into the elements to show. It runs in a worker (see
 * `parseInWorker`), because a few kilobytes of hostile Markdown can keep the
 * parsers busy for minutes.
 */
import type { Element, Root as HtmlRoot } from 'hast';
import type { Root as MarkdownRoot, TableRow } from 'mdast';
import rehypeRaw from 'rehype-raw';
import rehypeSanitize from 'rehype-sanitize';
import rehypeSlug from 'rehype-slug';
import remarkGfm from 'remark-gfm';
import remarkParse from 'remark-parse';
import remarkRehype, { defaultHandlers, type Options } from 'remark-rehype';
import { unified } from 'unified';
import { visit } from 'unist-util-visit';
import { visitParents } from 'unist-util-visit-parents';
import { limitDepth } from './limitDepth';
import { documentSchema, ID_PREFIX } from './schema';

export type ParsedDocument =
  | { tree: HtmlRoot }
  /** Why the text is shown as it is written. */
  | { refusal: string };

/**
 * Rows keep the cells they have. The default pads each to the header's width,
 * so a short text could ask for millions of cells.
 */
const tableRow: NonNullable<NonNullable<Options['handlers']>['tableRow']> = (state, row: TableRow, table) => {
  const align = table?.type === 'table' ? table.align?.slice(0, row.children.length) : undefined;
  return defaultHandlers.tableRow(state, row, table?.type === 'table' && align ? { ...table, align } : table);
};

/** How many times its own size a text may expand to when it is shown. */
const MAX_EXPANSION = 10;

/** Table places any text may ask for, however short it is. */
const SMALL_GRID = 100_000;

/** A reason to show the text as it is written. */
class Refusal extends Error {}

/** Every use of a link definition repeats its address, however long. */
function limitDefinitions(length: number) {
  return (tree: MarkdownRoot) => {
    const sizes = new Map<string, number>();
    visit(tree, 'definition', (node) => {
      if (!sizes.has(node.identifier)) sizes.set(node.identifier, node.url.length + (node.title?.length ?? 0));
    });
    let total = 0;
    visit(tree, (node) => {
      if (node.type === 'linkReference' || node.type === 'imageReference') total += sizes.get(node.identifier) ?? 0;
    });
    if (total > length * MAX_EXPANSION) throw new Refusal('This text repeats its links too often to format, so it is shown as written.');
  };
}

/**
 * The page lays a table out as a grid of its rows and its widest row's
 * columns, so a few long rows and many short ones can exhaust its memory.
 */
function limitTables(length: number) {
  return (tree: HtmlRoot) => {
    const grids = new Map<Element, { rows: number; columns: number }>();
    visitParents(tree, { type: 'element', tagName: 'tr' }, (row: Element, ancestors) => {
      const table = [...ancestors].reverse().find((ancestor) => ancestor.type === 'element' && ancestor.tagName === 'table');
      if (table?.type !== 'element') return;
      const columns = row.children.reduce((total, cell) => {
        if (cell.type !== 'element') return total;
        const span = Number(cell.properties['colSpan'] ?? 1);
        // Browsers cap a span at 1000.
        return total + (span > 1 ? Math.min(span, 1_000) : 1);
      }, 0);
      const grid = grids.get(table) ?? { rows: 0, columns: 0 };
      grids.set(table, { rows: grid.rows + 1, columns: Math.max(grid.columns, columns) });
    });
    const places = [...grids.values()].reduce((total, grid) => total + grid.rows * grid.columns, 0);
    if (places > Math.max(SMALL_GRID, length * MAX_EXPANSION)) {
      throw new Refusal('This text has a table too large to format, so it is shown as written.');
    }
  };
}

/** Source positions are not needed to show the document. */
function dropPositions() {
  return (tree: HtmlRoot) => visit(tree, (node) => { delete node.position; });
}

export function parseDocument(markdown: string): ParsedDocument {
  const processor = unified()
    .use(remarkParse)
    .use(remarkGfm)
    .use(limitDefinitions, markdown.length)
    // Footnote ids get the prefix from the sanitizer, like all others.
    .use(remarkRehype, { allowDangerousHtml: true, clobberPrefix: '', handlers: { tableRow } })
    .use(rehypeRaw)
    .use(rehypeSanitize, documentSchema)
    .use(limitTables, markdown.length)
    .use(rehypeSlug, { prefix: ID_PREFIX })
    .use(limitDepth)
    .use(dropPositions);
  try {
    return { tree: processor.runSync(processor.parse(markdown)) };
  } catch (error) {
    // The parsers recurse, so text nested thousands deep ends their stack.
    return {
      refusal: error instanceof Refusal
        ? error.message
        : 'This text is nested too deep to format, so it is shown as written.',
    };
  }
}
