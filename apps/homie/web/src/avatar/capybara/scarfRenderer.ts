import type { ScarfNode } from '@/avatar/capybara/physics';

let cachedLinenPattern: CanvasPattern | null = null;
let cachedTailBuffer: HTMLCanvasElement | null = null;

function getTailBuffer(width: number, height: number, dpr: number): HTMLCanvasElement | null {
  if (typeof document === 'undefined') return null;
  const pxW = Math.max(1, Math.round(width * dpr));
  const pxH = Math.max(1, Math.round(height * dpr));
  if (!cachedTailBuffer) {
    cachedTailBuffer = document.createElement('canvas');
  }
  if (cachedTailBuffer.width !== pxW || cachedTailBuffer.height !== pxH) {
    cachedTailBuffer.width = pxW;
    cachedTailBuffer.height = pxH;
  }
  return cachedTailBuffer;
}

/**
 * Generates an offscreen fine herringbone ivory-linen weave texture tile so the procedural
 * Turing paper-tape scarf matches the tactile handmade craft of the needle-felted wool body.
 */
function getLinenPattern(ctx: CanvasRenderingContext2D): CanvasPattern | null {
  if (cachedLinenPattern) return cachedLinenPattern;
  if (typeof document === 'undefined') return null;

  const tile = document.createElement('canvas');
  tile.width = 16;
  tile.height = 16;
  const tctx = tile.getContext('2d');
  if (!tctx) return null;

  tctx.fillStyle = '#F3EBDC';
  tctx.fillRect(0, 0, 16, 16);

  // Subtle woven linen warp/weft grain
  tctx.fillStyle = 'rgba(182, 164, 138, 0.28)';
  for (let y = 0; y < 16; y += 2) {
    for (let x = y % 4 === 0 ? 0 : 1; x < 16; x += 2) {
      tctx.fillRect(x, y, 1, 1);
    }
  }
  tctx.fillStyle = 'rgba(255, 253, 248, 0.42)';
  for (let y = 1; y < 16; y += 4) {
    tctx.fillRect(0, y, 16, 1);
  }

  cachedLinenPattern = ctx.createPattern(tile, 'repeat');
  return cachedLinenPattern;
}

/**
 * Draws the snug wrapped ivory woven collar hugging the capybara's neck pinch (body-local coords).
 */
export function drawScarfCollar(ctx: CanvasRenderingContext2D): void {
  const pattern = getLinenPattern(ctx);

  ctx.save();
  // Soft warm cast shadow onto the wool chest below the collar
  ctx.beginPath();
  ctx.moveTo(-34.5, -10.5);
  ctx.quadraticCurveTo(0, 4.5, 34.5, -10.5);
  ctx.quadraticCurveTo(37, -1, 34, 4.5);
  ctx.quadraticCurveTo(0, 17.5, -34, 4.5);
  ctx.quadraticCurveTo(-37, -1, -34.5, -10.5);
  ctx.closePath();
  ctx.fillStyle = 'rgba(54, 29, 12, 0.24)';
  ctx.filter = 'blur(2.5px)';
  ctx.fill();
  ctx.filter = 'none';

  // Main wrapped ivory linen collar silhouette (snugly hugging the neck contour)
  ctx.beginPath();
  ctx.moveTo(-34.8, -13.2);
  ctx.quadraticCurveTo(0, -1.8, 34.8, -13.2);
  ctx.bezierCurveTo(38.2, -11.6, 38.4, -3.2, 34.6, -0.4);
  ctx.quadraticCurveTo(0, 11.2, -34.6, -0.4);
  ctx.bezierCurveTo(-38.4, -3.2, -38.2, -11.6, -34.8, -13.2);
  ctx.closePath();

  const collarGrad = ctx.createLinearGradient(-38, -13, 38, 10);
  collarGrad.addColorStop(0, '#D9CCB7');
  collarGrad.addColorStop(0.24, '#F5EEE0');
  collarGrad.addColorStop(0.72, '#EFE6D5');
  collarGrad.addColorStop(1, '#D3C5AE');
  ctx.fillStyle = collarGrad;
  ctx.fill();

  if (pattern) {
    ctx.save();
    ctx.clip();
    ctx.globalAlpha = 0.55;
    ctx.fillStyle = pattern;
    ctx.fillRect(-42, -16, 84, 30);
    ctx.restore();
  }

  // Delicate center linen fold line
  ctx.beginPath();
  ctx.moveTo(-34.5, -6.5);
  ctx.quadraticCurveTo(0, 4.5, 34.5, -6.5);
  ctx.strokeStyle = 'rgba(148, 126, 98, 0.24)';
  ctx.lineWidth = 0.95;
  ctx.stroke();

  ctx.restore();
}

/**
 * Draws the tactile folded linen knot tuck OVER the origin of the fluttering tail so the
 * paper-tape ribbon emerges naturally from inside the knot (body-local coords).
 */
export function drawScarfKnot(ctx: CanvasRenderingContext2D, tailDir: number): void {
  const dir = tailDir >= 0 ? 1 : -1;
  const pattern = getLinenPattern(ctx);

  ctx.save();
  ctx.translate(dir * 24.5, -4.5);
  ctx.rotate(dir * 0.2);

  ctx.beginPath();
  ctx.roundRect(-6.2, -6.8, 12.2, 13.6, 4.2);
  const knotGrad = ctx.createLinearGradient(-6, -7, 6, 7);
  knotGrad.addColorStop(0, '#F7F1E5');
  knotGrad.addColorStop(0.58, '#EAE0CE');
  knotGrad.addColorStop(1, '#D1C2AA');
  ctx.fillStyle = knotGrad;
  ctx.shadowColor = 'rgba(54, 29, 12, 0.22)';
  ctx.shadowBlur = 4;
  ctx.shadowOffsetY = 1.5;
  ctx.fill();
  ctx.shadowColor = 'transparent';

  if (pattern) {
    ctx.save();
    ctx.clip();
    ctx.globalAlpha = 0.52;
    ctx.fillStyle = pattern;
    ctx.fillRect(-9, -9, 18, 18);
    ctx.restore();
  }

  ctx.strokeStyle = 'rgba(148, 126, 98, 0.28)';
  ctx.lineWidth = 0.85;
  ctx.stroke();
  ctx.restore();
}

/**
 * Draws the 8-segment physics-driven fluttering Turing paper-tape tail onto an isolated offscreen
 * layer so the 3 punched circular holes cleanly reveal whatever is behind the ribbon (desktop air
 * OR the capybara's caramel wool chest) without ever cutting into the main canvas body.
 */
export function drawScarfTail(
  mainCtx: CanvasRenderingContext2D,
  stageWidth: number,
  stageHeight: number,
  dpr: number,
  chain: ScarfNode[],
  time: number,
  thinkingBlend: number,
  skin: string,
): void {
  if (chain.length < 3) return;
  const buffer = getTailBuffer(stageWidth, stageHeight, dpr);
  const ctx = buffer?.getContext('2d');
  if (!buffer || !ctx) return;

  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, stageWidth, stageHeight);

  const pattern = getLinenPattern(ctx);

  const leftPts: { x: number; y: number }[] = [];
  const rightPts: { x: number; y: number }[] = [];

  for (let i = 0; i < chain.length; i += 1) {
    const p = chain[i];
    const prev = chain[Math.max(0, i - 1)];
    const next = chain[Math.min(chain.length - 1, i + 1)];
    if (!p || !prev || !next) continue;

    const tx = next.x - prev.x;
    const ty = next.y - prev.y;
    const len = Math.hypot(tx, ty) || 1;
    const nx = -ty / len;
    const ny = tx / len;
    const frac = i / (chain.length - 1);
    const halfW = 5.8 * (1 - frac) + 5.1 * frac;

    leftPts.push({ x: p.x + nx * halfW, y: p.y + ny * halfW });
    rightPts.push({ x: p.x - nx * halfW, y: p.y - ny * halfW });
  }

  const start = chain[0];
  const end = chain[chain.length - 1];
  const lastLeft = leftPts[leftPts.length - 1];
  const lastRight = rightPts[rightPts.length - 1];
  if (!start || !end || !lastLeft || !lastRight) return;

  // Rounded tape tip control point
  const prevEnd = chain[chain.length - 2] ?? start;
  const tipDx = end.x - prevEnd.x;
  const tipDy = end.y - prevEnd.y;
  const tipLen = Math.hypot(tipDx, tipDy) || 1;
  const tipControlX = end.x + (tipDx / tipLen) * 4.2;
  const tipControlY = end.y + (tipDy / tipLen) * 4.2;

  // Build reusable ribbon path
  const traceRibbon = () => {
    ctx.beginPath();
    const firstLeft = leftPts[0];
    if (!firstLeft) return;
    ctx.moveTo(firstLeft.x, firstLeft.y);
    for (let i = 1; i < leftPts.length; i += 1) {
      const pt = leftPts[i];
      if (pt) ctx.lineTo(pt.x, pt.y);
    }
    ctx.quadraticCurveTo(tipControlX, tipControlY, lastRight.x, lastRight.y);
    for (let i = rightPts.length - 2; i >= 0; i -= 1) {
      const pt = rightPts[i];
      if (pt) ctx.lineTo(pt.x, pt.y);
    }
    ctx.closePath();
  };

  ctx.save();
  // Soft drop shadow beneath the fluttering tail
  traceRibbon();
  ctx.shadowColor = 'rgba(42, 24, 12, 0.2)';
  ctx.shadowBlur = 6;
  ctx.shadowOffsetY = 2.5;

  const grad = ctx.createLinearGradient(start.x, start.y, end.x, end.y);
  grad.addColorStop(0, '#DFD3BE');
  grad.addColorStop(0.35, '#F5EEE0');
  grad.addColorStop(0.8, '#EFE6D6');
  grad.addColorStop(1, '#E7DCC9');
  ctx.fillStyle = grad;
  ctx.fill();
  ctx.shadowColor = 'transparent';

  // Overlay woven linen micro-pattern & subtle stitched border
  ctx.save();
  traceRibbon();
  ctx.clip();
  if (pattern) {
    ctx.globalAlpha = 0.52;
    ctx.fillStyle = pattern;
    ctx.fillRect(
      Math.min(start.x, end.x) - 24,
      Math.min(start.y, end.y) - 24,
      Math.abs(end.x - start.x) + 48,
      Math.abs(end.y - start.y) + 48,
    );
  }
  ctx.restore();

  traceRibbon();
  ctx.strokeStyle = 'rgba(156, 134, 105, 0.28)';
  ctx.lineWidth = 0.85;
  ctx.stroke();

  // 3 signature Turing paper-tape circular punched holes near tail tip
  const holeIndices = [4, 5, 6];
  const pulseColor = skin === 'glass' ? '#5E66F2' : '#D4733B';

  for (let k = 0; k < holeIndices.length; k += 1) {
    const idx = holeIndices[k];
    const p = idx !== undefined ? chain[idx] : undefined;
    if (!p) continue;

    // Punch crisp circular perforation hole
    ctx.save();
    ctx.globalCompositeOperation = 'destination-out';
    ctx.beginPath();
    ctx.arc(p.x, p.y, 1.85, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();

    // Subtle shaded inner linen perforation rim
    ctx.beginPath();
    ctx.arc(p.x, p.y, 1.95, 0, Math.PI * 2);
    ctx.strokeStyle = 'rgba(128, 104, 78, 0.42)';
    ctx.lineWidth = 0.75;
    ctx.stroke();

    // While thinking, warm oracle pulse travels sequentially across the 3 punched tape holes
    if (thinkingBlend > 0.04) {
      const wave = Math.max(0, Math.sin(time * 6.5 - k * 1.35));
      const alpha = thinkingBlend * (0.28 + 0.72 * wave);
      ctx.save();
      ctx.globalAlpha = alpha;
      ctx.fillStyle = pulseColor;
      ctx.beginPath();
      ctx.arc(p.x, p.y, 1.8 + wave * 0.5, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
    }
  }

  ctx.restore();

  // Composite the perforated ribbon cleanly onto the main stage
  mainCtx.save();
  mainCtx.drawImage(buffer, 0, 0, stageWidth, stageHeight);
  mainCtx.restore();
}
