// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  MAX_WIDGET_SIZE_SUGGESTIONS,
  WIDGET_SIZE_SUGGESTIONS_STORAGE_KEY,
  _resetWidgetSizeSuggestionsForTesting,
  rememberWidgetSize,
  rememberedWidgetSize,
} from './widgetSizeSuggestions';

beforeEach(() => {
  localStorage.clear();
  _resetWidgetSizeSuggestionsForTesting();
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe('widgetSizeSuggestions', () => {
  it('stores all suggestions under one bounded LRU key', () => {
    for (let i = 0; i < MAX_WIDGET_SIZE_SUGGESTIONS + 5; i += 1) {
      rememberWidgetSize(`widget-${i}`, 'tall');
    }
    expect(localStorage.length).toBe(1);
    expect(localStorage.getItem(WIDGET_SIZE_SUGGESTIONS_STORAGE_KEY)).toBeTruthy();
    expect(rememberedWidgetSize('widget-0')).toBeUndefined();
    expect(rememberedWidgetSize('widget-4')).toBeUndefined();
    expect(rememberedWidgetSize('widget-5')).toBe('tall');
    expect(rememberedWidgetSize(`widget-${MAX_WIDGET_SIZE_SUGGESTIONS + 4}`)).toBe('tall');
  });

  it('refreshes recency when an existing instance is updated', () => {
    rememberWidgetSize('keep-me', 'tall');
    for (let i = 0; i < MAX_WIDGET_SIZE_SUGGESTIONS - 1; i += 1) {
      rememberWidgetSize(`other-${i}`, 'medium');
    }
    rememberWidgetSize('keep-me', 'medium');
    rememberWidgetSize('newest', 'tall');
    expect(rememberedWidgetSize('keep-me')).toBe('medium');
    expect(rememberedWidgetSize('other-0')).toBeUndefined();
  });

  it('falls back to bounded in-memory storage when localStorage fails', () => {
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new DOMException('Quota exceeded', 'QuotaExceededError');
    });
    rememberWidgetSize('clip-a', 'tall');
    expect(rememberedWidgetSize('clip-a')).toBe('tall');
  });
});
