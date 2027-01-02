import { computed, effect } from '@preact/signals';
import {
  THEME_EFFECTS_STORAGE_KEY, MORE_CONTRAST_QUERY, REDUCED_TRANSPARENCY_QUERY,
  themeEffectsAttribute, parseThemeEffects, resolveReducedThemeEffects, type ThemeEffectsPref,
} from '@lucidos/appearance';
import { pageOwned, pageSetup, pageSignal } from '../store/workspaceState';

function query(media: string): MediaQueryList | null {
  return typeof window !== 'undefined' && typeof window.matchMedia === 'function'
    ? window.matchMedia(media)
    : null;
}
const transparencyQuery = pageOwned(query(REDUCED_TRANSPARENCY_QUERY));
const contrastQuery = pageOwned(query(MORE_CONTRAST_QUERY));

export const themeEffectsPreference = pageSignal<ThemeEffectsPref>(
  parseThemeEffects(localStorage.getItem(THEME_EFFECTS_STORAGE_KEY)),
);

export const osReducesTransparency = pageSignal(transparencyQuery?.matches === true);
export const osPrefersMoreContrast = pageSignal(contrastQuery?.matches === true);

pageSetup(() => transparencyQuery?.addEventListener?.('change', (e) => {
  osReducesTransparency.value = e.matches;
}));
pageSetup(() => contrastQuery?.addEventListener?.('change', (e) => {
  osPrefersMoreContrast.value = e.matches;
}));

export const reducedThemeEffects = computed(() => resolveReducedThemeEffects(
  themeEffectsPreference.value, osReducesTransparency.value, osPrefersMoreContrast.value,
));

export function installThemeEffectsAttribute(): () => void {
  return effect(() => {
    document.documentElement.setAttribute('data-theme-effects', themeEffectsAttribute(reducedThemeEffects.value));
  });
}
