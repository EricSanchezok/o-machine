export interface HomieSkinSpec {
  id: string;
  label: string;
  swatchClass: string;
}

/**
 * Extensible visual skin catalog.
 * Adding a new skin requires only a matching `[data-skin="<id>"]` block in `tokens.css`
 * and one entry here — zero Rust or feature-component changes.
 */
export const HOMIE_SKINS: readonly HomieSkinSpec[] = [
  { id: 'ivory', label: '玉纸', swatchClass: 'bg-swatch-ivory' },
  { id: 'glass', label: '晴空', swatchClass: 'bg-swatch-glass' },
];

export const DEFAULT_SKIN_ID = 'ivory';

export function resolveSkinId(raw: string | null | undefined): string {
  const normalized = raw?.trim().toLowerCase() ?? '';
  return HOMIE_SKINS.some((skin) => skin.id === normalized) ? normalized : DEFAULT_SKIN_ID;
}
