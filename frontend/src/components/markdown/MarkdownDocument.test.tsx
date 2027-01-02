import { fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import '../../test/documentWorker';
import type { ModelCardAsset } from '../../types/api';
import { MarkdownDocument } from './MarkdownDocument';

const { openUrl } = vi.hoisted(() => ({ openUrl: vi.fn(async () => ({ success: true })) }));

vi.mock('../../api/adapter', () => ({ api: { open_url: openUrl }, isAPIAvailable: () => true }));

const ID = '0123456789abcdef0123456789abcdef';

function asset(overrides: Partial<ModelCardAsset>): ModelCardAsset {
  return {
    id: ID,
    reference: 'logo.png',
    used_as: 'image',
    kind: 'stored',
    path: 'logo.png',
    size_bytes: 10,
    media_type: 'image/png',
    ...overrides,
  };
}

function show(markdown: string, assets: ModelCardAsset[] = []) {
  return render(<MarkdownDocument markdown={markdown} modelId="llm/acme/model" assets={assets} />);
}

afterEach(() => vi.clearAllMocks());

describe('MarkdownDocument', () => {
  it('renders GitHub-flavoured Markdown', () => {
    const { container } = show([
      '# One', '#### Four', '###### Six', '',
      '1. first', '   - nested', '2. second', '',
      '- [x] done', '- [ ] open', '',
      '| Name | Score |', '|:--|--:|', '| a | **9** |', '',
      '> quoted `code`', '', '---', '', '~~gone~~ https://example.com/auto', '',
      '```python', 'print("<b>")', '```', '', 'A note.[^1]', '', '[^1]: The footnote.',
    ].join('\n'));
    expect(screen.getByRole('heading', { level: 1, name: 'One' })).toBeInTheDocument();
    expect(screen.getByRole('heading', { level: 4, name: 'Four' })).toBeInTheDocument();
    expect(screen.getByRole('heading', { level: 6, name: 'Six' })).toBeInTheDocument();
    expect(container.querySelector('ol > li > ul > li')).toHaveTextContent('nested');
    expect(screen.getAllByRole('checkbox').map((box) => (box as HTMLInputElement).checked)).toEqual([true, false]);
    const table = screen.getByRole('table');
    expect(within(table).getByText('9').tagName).toBe('STRONG');
    expect(table.parentElement).toHaveClass('markdown-table');
    expect(container.querySelector('blockquote code')).toHaveTextContent('code');
    expect(container.querySelector('hr')).toBeInTheDocument();
    expect(container.querySelector('del')).toHaveTextContent('gone');
    expect(container.querySelector('pre code')).toHaveTextContent('print("<b>")');
    expect(screen.getByText('The footnote.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('link', { name: 'https://example.com/auto' }));
    expect(openUrl).toHaveBeenCalledWith('https://example.com/auto');
  });

  it('keeps the HTML cards use for layout', () => {
    const { container } = show(
      '<div align="center"><b>Hi</b><br><sup>1</sup></div>\n\n<details><summary>More</summary>\n\nHidden **text**\n\n</details>\n',
    );
    expect(container.querySelector('div[align="center"] b')).toHaveTextContent('Hi');
    expect(container.querySelector('details summary')).toHaveTextContent('More');
    expect(container.querySelector('details strong')).toHaveTextContent('text');
  });

  it('shows stored media through the asset scheme, by what the file is', () => {
    const { container } = show(
      '![Logo](a%20b.png)\n\n<img src="wide.png" alt="Wide" width="400" height="300">\n\n![clip](demo.gif)\n\n'
      + '<video poster="p.png"><source src="missing.webm"><source src="demo.mp4"></video>\n\n<audio src="v.wav"></audio>',
      [
        asset({ reference: 'a b.png', id: '1'.repeat(32) }),
        asset({ reference: 'wide.png', id: '2'.repeat(32) }),
        // A card may call a video an image.
        asset({ reference: 'demo.gif', id: '3'.repeat(32), media_type: 'video/mp4' }),
        asset({ reference: 'missing.webm', used_as: 'video', kind: 'repository', missing: { code: 'not_stored', message: 'no' } }),
        asset({ reference: 'demo.mp4', used_as: 'video', id: '4'.repeat(32), media_type: 'video/mp4' }),
        asset({ reference: 'p.png', id: '5'.repeat(32) }),
        asset({ reference: 'v.wav', used_as: 'audio', id: '6'.repeat(32), media_type: 'audio/wav' }),
      ],
    );
    const address = (digit: string) => `pumas-card-asset://asset/llm%2Facme%2Fmodel/${digit.repeat(32)}`;
    expect(screen.getByAltText('Logo')).toHaveAttribute('src', address('1'));
    expect(screen.getByAltText('Wide')).toHaveAttribute('width', '400');
    const videos = [...container.querySelectorAll('video')];
    expect(videos.map((video) => video.getAttribute('src'))).toEqual([address('3'), address('4')]);
    expect(videos[1]).toHaveAttribute('poster', address('5'));
    expect(videos[1]).toHaveAttribute('controls');
    expect(container.querySelector('audio')).toHaveAttribute('src', address('6'));
  });

  it('puts a placeholder with the reason where a file is not stored', () => {
    const { container } = show('![Plot](https://example.com/plot.png) ![Other](https://example.com/unknown.png)', [
      asset({
        reference: 'https://example.com/plot.png',
        kind: 'remote',
        missing: { code: 'not_stored', message: 'The server answered 404' },
      }),
    ]);
    expect(screen.getByText('The server answered 404')).toBeInTheDocument();
    expect(screen.getByText('This address cannot be shown')).toBeInTheDocument();
    expect(container.querySelector('img')).toBeNull();
  });

  it('replaces a stored file that fails to display', () => {
    show('![Logo](logo.png)', [asset({})]);
    fireEvent.error(screen.getByAltText('Logo'));
    expect(screen.getByText('The stored file could not be displayed')).toBeInTheDocument();
  });

  it('opens a relative link at its repository address and leaves others as text', () => {
    show('[guide](docs/guide.md) [lost](gone.md)', [
      asset({ reference: 'docs/guide.md', used_as: 'link', url: 'https://huggingface.co/acme/model/blob/abc/docs/guide.md' }),
      asset({ reference: 'gone.md', used_as: 'link', kind: 'repository' }),
    ]);
    fireEvent.click(screen.getByRole('link', { name: 'guide' }));
    expect(openUrl).toHaveBeenCalledWith('https://huggingface.co/acme/model/blob/abc/docs/guide.md');
    expect(screen.queryByRole('link', { name: 'lost' })).toBeNull();
    expect(screen.getByText('lost')).toBeInTheDocument();
  });

  it('scrolls to a section inside the document only', () => {
    const scrolled: Element[] = [];
    // jsdom has no layout, so it does not define scrollIntoView.
    Object.defineProperty(Element.prototype, 'scrollIntoView', {
      configurable: true,
      value(this: Element) { scrolled.push(this); },
    });
    try {
      render(<h2 id="how-to-use">App heading</h2>);
      show('[go](#how-to-use) [named](#Spot) [none](#nowhere)\n\n## How to use\n\n<a name="spot"></a>');
      fireEvent.click(screen.getByRole('link', { name: 'go' }));
      expect(scrolled).toEqual([screen.getByRole('heading', { name: 'How to use' })]);
      expect(document.activeElement).toBe(scrolled[0]);
      fireEvent.click(screen.getByRole('link', { name: 'named' }));
      expect(scrolled[1]).toHaveAttribute('id', 'user-content-spot');
      fireEvent.click(screen.getByRole('link', { name: 'none' }));
      expect(scrolled).toHaveLength(2);

      show('Text.[^1]\n\n[^1]: The note.');
      const reference = screen.getByRole('link', { name: '1' });
      expect(reference).toHaveAccessibleDescription('Footnotes');
      fireEvent.click(reference);
      expect(scrolled[2]).toHaveTextContent('The note.');
      fireEvent.click(screen.getByRole('link', { name: 'Back to reference 1' }));
      expect(scrolled[3]).toBe(reference);
      expect(openUrl).not.toHaveBeenCalled();
    } finally {
      Reflect.deleteProperty(Element.prototype, 'scrollIntoView');
    }
  });
});

it('shows an SVG written into the document only as the backend serves it', () => {
  const icon = 'data:image/svg+xml,%3Csvg xmlns=%22http://www.w3.org/2000/svg%22/%3E';
  show(`<img src="${icon}" alt="Listed">`, [asset({ reference: icon, media_type: 'image/svg+xml' })]);
  expect(screen.getByAltText('Listed')).toHaveAttribute('src', `pumas-card-asset://asset/llm%2Facme%2Fmodel/${ID}`);
  for (const unlisted of [icon, icon.replace('svg', 's&#10;vg'), icon.replace('svg+xml', 'other')]) {
    const { container, unmount } = show(`<img src="${unlisted}" alt="x">`);
    expect(container.querySelector('img')).toBeNull();
    unmount();
  }
});

it('shows a picture written into the document, and never links to one', () => {
  const icon = 'data:image/png;base64,iVBORw0KGgo=';
  const { container } = show(`<img src="${icon}" alt="Docs" onerror="window.pwned = 1"> [open](${icon.replaceAll(' ', '%20')})`);
  const image = screen.getByRole('img', { name: 'Docs' });
  expect(image).toHaveAttribute('src', icon);
  expect(image).not.toHaveAttribute('onerror');
  expect(container.querySelector('a')).toBeNull();
});

describe('hostile documents', () => {
  const attacks = [
    '<script>window.pwned = 1</script>',
    '<img src="x.png" onerror="window.pwned = 1" onload="window.pwned = 1">',
    '<svg onload="window.pwned = 1"><script>window.pwned = 1</script><a href="javascript:pwned">x</a></svg>',
    '<iframe src="https://example.com" srcdoc="<script>window.pwned = 1</script>"></iframe>',
    '<object data="https://example.com/x.swf"></object><embed src="https://example.com/x">',
    '<form action="https://example.com"><input name="password"><button>Send</button></form>',
    '<a href="javascript:window.pwned = 1">js</a> [md](javascript:alert(1)) <a href=" java&#10;script:alert(1)">split</a>',
    '<a href="data:text/html,<script>1</script>">data</a> [vb](vbscript:x) [file](file:///etc/passwd)',
    '<style>body { display: none }</style><link rel="stylesheet" href="https://example.com/x.css">',
    '<div style="position:fixed;inset:0;background:url(https://example.com/t.png)" class="btn">cover</div>',
    '<meta http-equiv="refresh" content="0;url=https://example.com"><base href="https://example.com/">',
    '<video src="https://example.com/a.mp4" autoplay onplay="x()"></video><audio src="https://example.com/a.mp3" autoplay></audio>',
    '<img srcset="https://example.com/a.png 2x" src="https://example.com/b.png"><picture><source srcset="https://example.com/c.png"><img src="https://example.com/d.png"></picture>',
    '<table background="https://example.com/t.png"><tr><td background="https://example.com/u.png">x</td></tr></table>',
    '![x](data:text/html;base64,PHN2Zy8+) <video src="data:video/mp4;base64,AAAA"></video> ![y](javascript:alert(1)) ![z](pumas-artifact://0123456789abcdef0123456789abcdef)',
    '<math><mtext><img src=x onerror=alert(1)></mtext></math><noscript><p title="</noscript><img src=x onerror=alert(1)>">',
  ];

  it.each(attacks)('%s leaves nothing active and loads nothing', (attack) => {
    const { container } = show(`Before\n\n${attack}\n\nAfter`);
    for (const element of container.querySelectorAll('*')) {
      // The placeholder's own icon is the only SVG.
      if (element.closest('.markdown-missing-icon')) continue;
      expect([
        'script', 'style', 'iframe', 'object', 'embed', 'form', 'button', 'svg', 'math', 'link', 'meta', 'base',
        'img', 'video', 'audio', 'source',
      ]).not.toContain(element.localName);
      for (const { name, value } of element.attributes) {
        expect(name).not.toMatch(/^on|^style$|^srcset$|^background$|^action$/);
        if (name === 'href') expect(value).toMatch(/^(https?:|#)/);
        if (name === 'class') expect(value).toMatch(/^markdown-/);
        expect(name).not.toBe('src');
      }
      if (element.localName === 'input') expect(element).toBeDisabled();
    }
    expect(container).toHaveTextContent('Before');
    expect((window as unknown as { pwned?: number }).pwned).toBeUndefined();
  });

  it('keeps document ids apart from the ids of the app', () => {
    const { container } = show('<div id="root" name="body">x</div>\n\n# Root');
    const ids = [...container.querySelectorAll('[id]')].map((element) => element.id);
    expect(ids).toHaveLength(2);
    expect(ids.every((id) => id.startsWith('user-content-'))).toBe(true);
    expect(container.querySelector('[name]')).toHaveAttribute('name', 'user-content-body');
  });

  it('survives text nested deeper than a page can be', () => {
    const { container, unmount } = show(`${'<div>'.repeat(2_000)}deep${'</div>'.repeat(2_000)}`);
    expect(container).toHaveTextContent('deep');
    let depth = 0;
    for (let node = container.firstElementChild; node; node = node.firstElementChild) depth += 1;
    expect(depth).toBeLessThan(600);
    unmount();
    // Past what the parsers can take, the text is shown as written.
    const quotes = show(`${'<b>'.repeat(20_000)}deepest`);
    expect(quotes.container).toHaveTextContent('deepest');
  });
});
