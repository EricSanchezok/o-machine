import { motion } from 'motion/react';
import { useEffect, useRef, useState, type WheelEvent } from 'react';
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
import { Popover } from '@/design/primitives/Popover';
import { ScrollArea } from '@/design/primitives/ScrollArea';
import { Slider } from '@/design/primitives/Slider';

const ROUNDNESS_SYNC_THROTTLE_MS = 75;

export interface AvatarSkinPickerProps {
  panelSkin: string;
  avatarSkin: string;
  avatarRoundness: number;
  onChangeSkin: (skin: string) => void;
  onChangeRoundness: (roundness: number) => void;
}

function SkinSwatchDot({ skinId, panelSkin }: { skinId: string; panelSkin: string }) {
  const resolved = resolveBoopFaceSkin(skinId, panelSkin);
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
  panelSkin,
  avatarSkin,
  avatarRoundness,
  onChangeSkin,
  onChangeRoundness,
}: AvatarSkinPickerProps) {
  const [open, setOpen] = useState(false);
  const [activeSeriesId, setActiveSeriesId] = useState<string>('curated');
  const [localRoundness, setLocalRoundness] = useState<number>(avatarRoundness);

  const lastSentAtRef = useRef(0);
  const lastSentValueRef = useRef(avatarRoundness);
  const pendingRoundnessRef = useRef<number | null>(null);
  const trailingTimerRef = useRef<number | null>(null);

  useEffect(() => {
    if (pendingRoundnessRef.current !== null && avatarRoundness !== pendingRoundnessRef.current) {
      return;
    }
    pendingRoundnessRef.current = null;
    lastSentValueRef.current = avatarRoundness;
    setLocalRoundness(avatarRoundness);
  }, [avatarRoundness]);

  useEffect(() => {
    return () => {
      if (trailingTimerRef.current !== null) {
        window.clearTimeout(trailingTimerRef.current);
      }
    };
  }, []);

  function flushRoundness(value: number) {
    if (trailingTimerRef.current !== null) {
      window.clearTimeout(trailingTimerRef.current);
      trailingTimerRef.current = null;
    }
    if (value === lastSentValueRef.current) return;
    lastSentAtRef.current = performance.now();
    lastSentValueRef.current = value;
    pendingRoundnessRef.current = value;
    onChangeRoundness(value);
  }

  function handleRoundnessChange(next: number) {
    setLocalRoundness(next);
    const now = performance.now();
    const elapsed = now - lastSentAtRef.current;
    if (elapsed >= ROUNDNESS_SYNC_THROTTLE_MS) {
      flushRoundness(next);
    } else {
      if (trailingTimerRef.current !== null) {
        window.clearTimeout(trailingTimerRef.current);
      }
      trailingTimerRef.current = window.setTimeout(() => {
        trailingTimerRef.current = null;
        flushRoundness(next);
      }, ROUNDNESS_SYNC_THROTTLE_MS - elapsed);
    }
  }

  function handleRoundnessCommit(finalValue: number) {
    setLocalRoundness(finalValue);
    flushRoundness(finalValue);
  }

  function handleSeriesWheel(ev: WheelEvent<HTMLDivElement>) {
    const el = ev.currentTarget;
    if (Math.abs(ev.deltaY) > Math.abs(ev.deltaX) && el.scrollWidth > el.clientWidth) {
      el.scrollLeft += ev.deltaY;
    }
  }

  const displayedRoundness = localRoundness;
  const currentTitle = getAvatarSkinTitle(avatarSkin, panelSkin);
  const activeSeries = SKIN_SERIES.find((s) => s.id === activeSeriesId);

  return (
    <Popover
      open={open}
      onOpenChange={setOpen}
      side="bottom"
      align="end"
      initialFocus={false}
      className="w-80 space-y-3 p-3"
      trigger={
        <motion.button
          type="button"
          whileTap={{ scale: 0.95 }}
          transition={SPRING_SNAPPY}
          className="inline-flex cursor-pointer items-center gap-1.5 rounded-pill bg-floating px-3 py-1 text-xs font-medium text-primary shadow-float transition-colors outline-none hover:bg-wash-hover focus:outline-none"
        >
          <SkinSwatchDot skinId={avatarSkin} panelSkin={panelSkin} />
          <span className="max-w-28 truncate">{currentTitle}</span>
          <CaretDownIcon className="h-3 w-3 text-muted" />
        </motion.button>
      }
    >
      {/* Series filter strip: Curated + all 17 BoopFace Chinese material series */}
      <div
        onWheel={handleSeriesWheel}
        className="homie-scroll flex items-center gap-1 overflow-x-auto py-0.5"
      >
        <button
          type="button"
          onClick={() => setActiveSeriesId('curated')}
          className={cn(
            'shrink-0 cursor-pointer rounded-pill px-2.5 py-1 text-2xs font-medium transition-colors outline-none focus:outline-none',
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
              'shrink-0 cursor-pointer rounded-pill px-2.5 py-1 text-2xs font-medium transition-colors outline-none focus:outline-none',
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
                      'flex cursor-pointer items-center gap-1.5 rounded-sm px-2 py-1.5 text-left text-2xs transition-colors outline-none focus:outline-none',
                      selected
                        ? 'bg-accent-wash font-medium text-primary'
                        : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
                    )}
                  >
                    <SkinSwatchDot skinId={item.id} panelSkin={panelSkin} />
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
                      'flex cursor-pointer items-center gap-1.5 rounded-sm px-2 py-1.5 text-left text-2xs transition-colors outline-none focus:outline-none',
                      selected
                        ? 'bg-accent-wash font-medium text-primary'
                        : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
                    )}
                  >
                    <SkinSwatchDot skinId={code} panelSkin={panelSkin} />
                    <span className="min-w-0 flex-1 truncate">{info.title}</span>
                    {selected ? <CheckIcon className="h-3 w-3 shrink-0 text-accent" /> : null}
                  </button>
                );
              })}
        </div>
      </ScrollArea>

      {/* Head roundness tactile slider */}
      <div className="flex items-center justify-between gap-2 pt-1">
        <span className="shrink-0 text-2xs text-muted select-none">圆润度</span>
        <Slider
          label="桌宠圆润度"
          min={0}
          max={100}
          value={displayedRoundness}
          onChange={handleRoundnessChange}
          onCommit={handleRoundnessCommit}
        />
        <span className="w-7 shrink-0 text-right font-mono text-2xs text-secondary tabular-nums select-none">
          {displayedRoundness}
        </span>
      </div>
    </Popover>
  );
}

export default AvatarSkinPicker;
