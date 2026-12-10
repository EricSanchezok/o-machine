import { type BoopFaceSkin, loadSkins, SKIN_SERIES, SKINS } from 'boopface';

export interface CuratedAvatarSkin {
  id: 'auto' | BoopFaceSkin;
  label: string;
  preview: string;
}

/** Curated tactile presets harmonized with Homie's Warm Ivory & Clear Glass skins. */
export const CURATED_AVATAR_SKINS: readonly CuratedAvatarSkin[] = [
  { id: 'auto', label: '跟随皮肤', preview: '' },
  { id: '1010', label: '磨砂陶土', preview: '#d9997d' },
  { id: '1009', label: '白瓷', preview: '#f5f4ec' },
  { id: '1003', label: '墨玉', preview: '#2f6d5b' },
  { id: '201', label: '冰透蓝', preview: '#bfd2e9' },
  { id: '801', label: '雾白透银', preview: '#d8e4ea' },
  { id: '1302', label: '贝壳珍珠', preview: '#ecd8e6' },
  { id: '105', label: '琥珀橙', preview: '#db762b' },
  { id: '106', label: '鸢尾紫', preview: '#7846cf' },
];

const AUTO_SKIN_BY_UI_SKIN: Record<string, BoopFaceSkin> = {
  ivory: '1010', // 磨砂陶土 (Gems · Clay)
  glass: '201', // 冰透蓝 (Ice glass · Blue)
};

export function isValidBoopFaceSkin(code: string): code is BoopFaceSkin {
  return Object.hasOwn(SKINS, code);
}

/**
 * Resolves Homie's persisted `avatarSkin` preference (`"auto"` or a permanent 3–4 digit skin ID)
 * into a concrete BoopFace skin code harmonized with the active UI skin.
 */
export function resolveBoopFaceSkin(avatarSkinPref: string, uiSkin: string): BoopFaceSkin {
  if (avatarSkinPref !== 'auto' && isValidBoopFaceSkin(avatarSkinPref)) {
    return avatarSkinPref;
  }
  return AUTO_SKIN_BY_UI_SKIN[uiSkin] ?? '1010';
}

export function getAvatarSkinTitle(avatarSkinPref: string, uiSkin: string): string {
  if (avatarSkinPref === 'auto') {
    const resolved = resolveBoopFaceSkin('auto', uiSkin);
    const info = SKINS[resolved];
    return info ? `自动 · ${info.title}` : '自动';
  }
  if (isValidBoopFaceSkin(avatarSkinPref)) {
    return SKINS[avatarSkinPref].title;
  }
  return avatarSkinPref;
}

let skinsLoadedPromise: Promise<void> | null = null;

/** Preloads BoopFace's dynamic skin painter bundle once cleanly. */
export function ensureBoopFaceSkinsLoaded(): Promise<void> {
  if (!skinsLoadedPromise) {
    skinsLoadedPromise = loadSkins();
  }
  return skinsLoadedPromise;
}

export type { BoopFaceSkin };
export { SKIN_SERIES, SKINS };
