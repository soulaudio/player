// Thumbnail sizing, mirrored from the server. The cover endpoint snaps any
// requested size to this ladder (crates/soul-audio-server/src/proto/native.rs,
// `snap_thumb_size`), so the client snaps to the SAME ladder before building the
// URL: a grid asking for "the width this tile actually paints" then yields one of
// a few stable URLs (not a different one per pixel of container width), which
// keeps the browser and on-disk caches well-bucketed instead of thrashing.
const LADDER = [128, 256, 512, 1024];

/**
 * The ladder size nearest `px` (matching the server's nearest-rung rule). Pass
 * the tile's painted width times `devicePixelRatio` so a 176px tile on a 1x
 * display fetches a 128px cover, while the same tile on a 2x display fetches 256
 * and stays crisp. Guards against a zero/NaN measurement by falling back to 256.
 */
export function snapThumbSize(px: number): number {
  if (!Number.isFinite(px) || px <= 0) {
    return 256;
  }
  let best = LADDER[0];
  for (const rung of LADDER) {
    if (Math.abs(rung - px) < Math.abs(best - px)) {
      best = rung;
    }
  }
  return best;
}
