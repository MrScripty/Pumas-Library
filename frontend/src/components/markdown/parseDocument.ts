/**
 * Parsing of a document into the elements to show. It runs in a worker (see
 * `parseInWorker`), because a few kilobytes of hostile Markdown can keep the
 * parsers busy for minutes.
 */
import type { Element, Nodes, Root as HtmlRoot } from 'hast';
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

/** How many times its own size a text's link definitions may expand it to. */
const MAX_EXPANSION = 10;

/** Table places a text may ask for beyond the cells it has. */
const MAX_EMPTY_PLACES = 100_000;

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

/** Rows of one table section as the page lays them out. */
interface Grid {
  rows: number;
  /** Places the widest row takes, with what reaches down from rows above. */
  columns: number;
  cells: number;
  /** Places that reach down into later rows, by the row they end before. */
  open: Map<number, number>;
  reaching: number;
}

/** How far a cell reaches; browsers cap both spans. */
function span(cell: Element, name: 'colSpan' | 'rowSpan', most: number): number {
  const value = Number(cell.properties[name] ?? 1);
  // A row span of zero reaches to the end of the section.
  if (name === 'rowSpan' && value === 0) return most;
  return value > 1 ? Math.min(value, most) : 1;
}

/**
 * The page lays a table out as a grid of its rows and its widest row's
 * columns, so a short text can ask for a grid that exhausts its memory.
 */
function limitTables() {
  return (tree: HtmlRoot) => {
    const grids = new Map<Element, Map<Nodes, Grid>>();
    visitParents(tree, { type: 'element', tagName: 'tr' }, (row: Element, ancestors) => {
      const section = ancestors.at(-1);
      const table = [...ancestors].reverse()
        .find((ancestor) => ancestor.type === 'element' && ancestor.tagName === 'table');
      if (table?.type !== 'element' || !section) return;
      const sections = grids.get(table) ?? new Map<Nodes, Grid>();
      grids.set(table, sections);
      const grid = sections.get(section) ?? { rows: 0, columns: 0, cells: 0, open: new Map<number, number>(), reaching: 0 };
      sections.set(section, grid);
      grid.reaching -= grid.open.get(grid.rows) ?? 0;
      let columns = grid.reaching;
      for (const cell of row.children) {
        if (cell.type !== 'element') continue;
        const width = span(cell, 'colSpan', 1_000);
        const height = span(cell, 'rowSpan', 65_534);
        columns += width;
        grid.cells += 1;
        if (height > 1) {
          const end = grid.rows + height;
          grid.open.set(end, (grid.open.get(end) ?? 0) + width);
          grid.reaching += width;
        }
      }
      grid.rows += 1;
      grid.columns = Math.max(grid.columns, columns);
    });
    let empty = 0;
    for (const sections of grids.values()) {
      const parts = [...sections.values()];
      const columns = Math.max(...parts.map((grid) => grid.columns));
      for (const grid of parts) empty += grid.rows * columns - grid.cells;
    }
    if (empty > MAX_EMPTY_PLACES) {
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
    .use(limitTables)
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
