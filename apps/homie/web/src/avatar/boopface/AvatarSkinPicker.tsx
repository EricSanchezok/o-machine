import { motion } from 'motion/react';
import { useState } from 'react';
import {
  CURATED_AVATAR_SKINS,
  getAvatarSkinTitle,
  resolveBoopFaceSkin,
  SKIN_SERIES,
  SKINS,
} from '@/avatar/boopface/skins';
import { cn } from '@/design/cn';
import { CaretDownIcon, CheckIcon } from '@/design/icons';
import { SPRING_SNAPPY } from '@/design/motion';
import { Popover, ScrollArea } from '@/design/primitives';

export interface AvatarSkinPickerProps {
  uiSkin: string;
  avatarSkin: string;
  avatarRoundness: number;
  onChangeSkin: (skin: string) => void;
  onChangeRoundness: (roundness: number) => void;
}

function SkinSwatchDot({ skinId, uiSkin }: { skinId: string; uiSkin: string }) {
  const resolved = resolveBoopFaceSkin(skinId, uiSkin);
  const info = SKINS[resolved];
  const c0 = info?.base[0] ?? '#e6b59a';
  const c1 = info?.base[2] ?? info?.base[1] ?? '#c58065';
  return (
    <span
      aria-hidden="true"
      className="h-3 w-3 shrink-0 rounded-pill shadow-xs"
      style={{
        background: `linear-gradient(135deg, ${c0} 0%, ${c1} 100%)`,
      }}
    />
  );
}

/**
 * Compact borderless skin & roundness selector for Homie's 3D BoopFace companion.
 * Lives inside `src/avatar/` so dynamic 188-skin material swatch previews remain cleanly
 * encapsulated inside the avatar visual sandbox.
 */
export function AvatarSkinPicker({
  uiSkin,
  avatarSkin,
  avatarRoundness,
  onChangeSkin,
  onChangeRoundness,
}: AvatarSkinPickerProps) {
  const [open, setOpen] = useState(false);
  const [activeSeriesId, setActiveSeriesId] = useState<string>('curated');

  const currentTitle = getAvatarSkinTitle(avatarSkin, uiSkin);
  const activeSeries = SKIN_SERIES.find((s) => s.id === activeSeriesId);

  return (
    <Popover
      open={open}
      onOpenChange={setOpen}
      side="bottom"
      align="end"
      className="w-80 space-y-3 p-3"
      trigger={
        <motion.button
          type="button"
          whileTap={{ scale: 0.95 }}
          transition={SPRING_SNAPPY}
          className="inline-flex cursor-pointer items-center gap-1.5 rounded-pill bg-floating px-3 py-1 text-xs font-medium text-primary shadow-float transition-colors hover:bg-wash-hover"
        >
          <SkinSwatchDot skinId={avatarSkin} uiSkin={uiSkin} />
          <span className="max-w-28 truncate">{currentTitle}</span>
          <CaretDownIcon className="h-3 w-3 text-muted" />
        </motion.button>
      }
    >
      {/* Series filter strip: Curated + all 17 BoopFace Chinese material series */}
      <div className="homie-scroll flex items-center gap-1 overflow-x-auto pb-1">
        <button
          type="button"
          onClick={() => setActiveSeriesId('curated')}
          className={cn(
            'shrink-0 cursor-pointer rounded-pill px-2.5 py-1 text-2xs font-medium transition-colors',
            activeSeriesId === 'curated'
              ? 'bg-accent text-accent-fg'
              : 'bg-wash text-muted hover:text-primary',
          )}
        >
          精选
        </button>
        {SKIN_SERIES.map((series) => (
          <button
            key={series.id}
            type="button"
            onClick={() => setActiveSeriesId(series.id)}
            className={cn(
              'shrink-0 cursor-pointer rounded-pill px-2.5 py-1 text-2xs font-medium transition-colors',
              activeSeriesId === series.id
                ? 'bg-accent text-accent-fg'
                : 'bg-wash text-muted hover:text-primary',
            )}
          >
            {series.title}
          </button>
        ))}
      </div>

      {/* Swatch grid */}
      <ScrollArea className="h-44" viewportClassName="pr-1">
        <div className="grid grid-cols-2 gap-1.5">
          {activeSeriesId === 'curated'
            ? CURATED_AVATAR_SKINS.map((item) => {
                const selected = avatarSkin === item.id;
                return (
                  <button
                    key={item.id}
                    type="button"
                    onClick={() => onChangeSkin(item.id)}
                    className={cn(
                      'flex cursor-pointer items-center gap-1.5 rounded-sm px-2 py-1.5 text-left text-2xs transition-colors',
                      selected
                        ? 'bg-accent-wash font-medium text-primary'
                        : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
                    )}
                  >
                    <SkinSwatchDot skinId={item.id} uiSkin={uiSkin} />
                    <span className="min-w-0 flex-1 truncate">{item.label}</span>
                    {selected ? <CheckIcon className="h-3 w-3 shrink-0 text-accent" /> : null}
                  </button>
                );
              })
            : (activeSeries?.skins ?? []).map((code) => {
                const info = SKINS[code];
                const selected = avatarSkin === code;
                return (
                  <button
                    key={code}
                    type="button"
                    title={`${code} · ${info.title}`}
                    onClick={() => onChangeSkin(code)}
                    className={cn(
                      'flex cursor-pointer items-center gap-1.5 rounded-sm px-2 py-1.5 text-left text-2xs transition-colors',
                      selected
                        ? 'bg-accent-wash font-medium text-primary'
                        : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
                    )}
                  >
                    <SkinSwatchDot skinId={code} uiSkin={uiSkin} />
                    <span className="min-w-0 flex-1 truncate">{info.title}</span>
                    {selected ? <CheckIcon className="h-3 w-3 shrink-0 text-accent" /> : null}
                  </button>
                );
              })}
        </div>
      </ScrollArea>

      {/* Head roundness tactile slider */}
      <div className="flex items-center justify-between gap-3 pt-1">
        <span className="text-2xs text-muted">圆润度</span>
        <input
          type="range"
          aria-label="桌宠圆润度"
          min={0}
          max={100}
          value={avatarRoundness}
          onChange={(ev) => onChangeRoundness(Number(ev.target.value))}
          className="h-1.5 flex-1 cursor-pointer accent-accent"
        />
        <span className="w-7 text-right font-mono text-2xs text-secondary tabular-nums">
          {avatarRoundness}
        </span>
      </div>
    </Popover>
  );
}
