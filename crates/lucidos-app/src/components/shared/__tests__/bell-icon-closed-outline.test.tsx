// @vitest-environment jsdom
import { describe, it, expect } from 'vitest';
import { render } from 'preact';
import { BellIcon } from '../icons';

describe('BellIcon', () => {
  it('closes the bell body outline path so round linecaps do not overlap on the right shoulder', () => {
    const host = document.createElement('div');
    render(<BellIcon />, host);
    const paths = host.querySelectorAll('svg path');
    expect(paths.length).toBeGreaterThanOrEqual(2);
    const bodyPath = paths[0]!.getAttribute('d') ?? '';
    expect(bodyPath).toMatch(/[Zz]\s*$/);
  });
});
