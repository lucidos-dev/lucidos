// @vitest-environment jsdom
import { expect, it, vi } from 'vitest';

it('decodes entities once when no inert HTML document is available', async () => {
  vi.stubGlobal('document', { createElement: document.createElement.bind(document) });
  try {
    const { stripHtml } = await import('./escapeHtml');
    expect(stripHtml('<b>&amp;lt; &amp;gt; &amp;quot; &amp;#39; &amp;nbsp;</b>'))
      .toBe('&lt; &gt; &quot; &#39; &nbsp;');
    expect(stripHtml('&lt; &gt; &quot; &#39; &nbsp;&amp;')).toBe('< > " \'  &');
  } finally {
    vi.unstubAllGlobals();
  }
});
