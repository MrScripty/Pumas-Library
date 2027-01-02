import type { Element, ElementContent, Root } from 'hast';

/**
 * How deep elements may nest. It is the depth Chromium's own HTML parser
 * stops at; a deeper page can exhaust the layout engine's stack.
 */
const MAX_DEPTH = 512;

/** A rehype plugin that lifts anything nested too deep up to the limit. */
export function limitDepth() {
  return (tree: Root) => {
    const pending: { node: Root | Element; depth: number }[] = [{ node: tree, depth: 0 }];
    for (let next = pending.pop(); next; next = pending.pop()) {
      const { node, depth } = next;
      if (depth === MAX_DEPTH) node.children = textOf(node.children as ElementContent[]);
      for (const child of node.children) {
        if (child.type === 'element') pending.push({ node: child, depth: depth + 1 });
      }
    }
  };
}

/** The text inside `nodes`, in order, without their elements. */
function textOf(nodes: ElementContent[]): ElementContent[] {
  const text: ElementContent[] = [];
  const pending = [...nodes].reverse();
  for (let next = pending.pop(); next; next = pending.pop()) {
    if (next.type === 'text') text.push(next);
    else if (next.type === 'element') {
      for (let index = next.children.length - 1; index >= 0; index -= 1) {
        const child = next.children[index];
        if (child) pending.push(child);
      }
    }
  }
  return text;
}
