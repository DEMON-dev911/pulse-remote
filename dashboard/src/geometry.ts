type Box = { left: number; top: number; width: number; height: number };

/**
 * Maps a pointer position to 0..1 on the remote screen. The image is letterboxed inside `box`
 * (object-fit: contain), so positions on the black bars return null unless `clamp` is set.
 */
export function toScreen(box: Box, imageW: number, imageH: number, clientX: number, clientY: number, clamp = false) {
  const scale = Math.min(box.width / imageW, box.height / imageH);
  if (!(scale > 0)) return null;
  const x = (clientX - box.left - (box.width - imageW * scale) / 2) / (imageW * scale);
  const y = (clientY - box.top - (box.height - imageH * scale) / 2) / (imageH * scale);
  if (!clamp && (x < 0 || x > 1 || y < 0 || y > 1)) return null;
  const limit = (v: number) => Math.min(1, Math.max(0, v));
  return { x: limit(x), y: limit(y) };
}
