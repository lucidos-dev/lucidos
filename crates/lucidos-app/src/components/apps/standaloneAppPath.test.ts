import { describe, expect, it } from 'vitest';
import { parseStandaloneAppId } from './standaloneAppPath';

describe('parseStandaloneAppId', () => {
  it('parses gateway-scoped standalone app paths', () => {
    expect(parseStandaloneAppId('/dev/app/habit-tracker/', '/dev')).toBe('habit-tracker');
    expect(parseStandaloneAppId('/work/app/notes_2/', '/work')).toBe('notes_2');
  });

  it('parses direct engine standalone app paths with empty basePath', () => {
    expect(parseStandaloneAppId('/app/habit-tracker/', '')).toBe('habit-tracker');
  });

  it('rejects shell paths, nested files, missing trailing slash, and invalid IDs', () => {
    expect(parseStandaloneAppId('/dev/', '/dev')).toBeNull();
    expect(parseStandaloneAppId('/dev/app/', '/dev')).toBeNull();
    expect(parseStandaloneAppId('/dev/app/habit-tracker', '/dev')).toBeNull();
    expect(parseStandaloneAppId('/dev/app/habit-tracker/index.html', '/dev')).toBeNull();
    expect(parseStandaloneAppId('/dev/app/habit-tracker/sub/', '/dev')).toBeNull();
    expect(parseStandaloneAppId('/other/app/habit-tracker/', '/dev')).toBeNull();
    expect(parseStandaloneAppId('/dev/app/bad..id/', '/dev')).toBeNull();
  });
});
