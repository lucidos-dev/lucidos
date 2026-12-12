import { describe, expect, it } from 'vitest';
import { hasDangerousScheme } from './dangerousUrlScheme';

describe('hasDangerousScheme', () => {
  it('blocks javascript and vbscript schemes regardless of case', () => {
    expect(hasDangerousScheme('javascript:alert(1)')).toBe(true);
    expect(hasDangerousScheme('JaVaScRiPt:alert(1)')).toBe(true);
    expect(hasDangerousScheme('vbscript:msgbox(1)')).toBe(true);
  });

  it('strips leading C0 controls and embedded whitespace before matching', () => {
    expect(hasDangerousScheme('\u0000javascript:alert(1)')).toBe(true);
    expect(hasDangerousScheme('\u0007\u001fjavascript:alert(1)')).toBe(true);
    expect(hasDangerousScheme('java\tscript:alert(1)')).toBe(true);
    expect(hasDangerousScheme('java\nscript:alert(1)')).toBe(true);
    expect(hasDangerousScheme('  \r\n vbscript:msgbox(1)')).toBe(true);
  });

  it('anchors at the start so URLs merely containing the word pass', () => {
    expect(hasDangerousScheme('https://example.com/?next=javascript:alert(1)')).toBe(false);
    expect(hasDangerousScheme('https://example.com/vbscript:docs')).toBe(false);
  });

  it('acts as a deny list so legitimate non-http schemes stay openable', () => {
    expect(hasDangerousScheme('https://example.com')).toBe(false);
    expect(hasDangerousScheme('mailto:user@example.com')).toBe(false);
    expect(hasDangerousScheme('tel:+15551234567')).toBe(false);
    expect(hasDangerousScheme('file:///tmp/report.pdf')).toBe(false);
    expect(hasDangerousScheme('data:text/plain;base64,SGVsbG8=')).toBe(false);
  });
});
