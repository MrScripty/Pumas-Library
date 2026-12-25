import { describe, expect, it } from 'vitest';
import type { Nodes } from 'hast';
import { parseDocument } from './parseDocument';

function countElements(node: Nodes): number {
  if (!('children' in node)) return 0;
  return node.children.reduce((total, child) => total + countElements(child), node.type === 'element' ? 1 : 0);
}

describe('parseDocument', () => {
  it('gives a row only the cells it has', () => {
    const columns = 200;
    const text = `|${'a|'.repeat(columns)}\n|${'-|'.repeat(columns)}\n${'x\n'.repeat(400)}`;
    const parsed = parseDocument(text);
    expect('tree' in parsed && countElements(parsed.tree)).toBeLessThan(1_500);
  });

  it('refuses tables whose layout would be far larger than the text', () => {
    const refused = { refusal: expect.stringContaining('table too large') as string };
    const lopsided = `|${'a|'.repeat(5_000)}\n|${'-|'.repeat(5_000)}\n${'x\n'.repeat(5_000)}`;
    expect(parseDocument(lopsided)).toEqual(refused);
    expect(parseDocument(`<table>${'<tr><td colspan="1000">x</td></tr>'.repeat(5_000)}</table>`)).toEqual(refused);
    expect(parseDocument(`<table>${'<tr><td rowspan=9999>'.repeat(500)}</table>`)).toEqual(refused);
    expect(parseDocument(`<table>${'<tr><td rowspan=0>'.repeat(500)}</table>`)).toEqual(refused);
    // A full table is as large as its text.
    const full = `|${'a|'.repeat(200)}\n|${'-|'.repeat(200)}\n${`|${'b|'.repeat(200)}\n`.repeat(100)}`;
    expect(parseDocument(full)).toHaveProperty('tree');
    expect(parseDocument(`<table>${'<tr><td rowspan="3">x</td><td>y</td></tr>'.repeat(100)}</table>`)).toHaveProperty('tree');
    expect(parseDocument(`<table>${'<tr><td colspan="4">x</td></tr>'.repeat(50)}</table>`)).toHaveProperty('tree');
  });

  it('keeps the alignment of the cells a short row has', () => {
    const parsed = parseDocument('| a | b |\n|--:|:-:|\n| 1 |\n');
    expect(JSON.stringify(parsed)).toContain('"tagName":"td","properties":{"align":"right"}');
  });

  it('refuses link definitions that repeat a long address past the size of the text', () => {
    const text = `[a]: http://x/${'b'.repeat(5_000)}\n\n${'[a] '.repeat(1_000)}`;
    expect(parseDocument(text)).toEqual({ refusal: expect.stringContaining('repeats its links') as string });
    expect(parseDocument('[a]: https://example.com/page\n\n[a] and [a]')).toHaveProperty('tree');
  });
});
