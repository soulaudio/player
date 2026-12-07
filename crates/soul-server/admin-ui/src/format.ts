// Shared formatting helpers for the admin UI. formatBytes uses IEC binary
// units (1024-based, KiB/MiB/GiB/TiB) so its labels match the divisor it
// actually uses; both Dashboard's metrics and the upload dropzone's file
// sizes should read the same way.
export function formatBytes(bytes: number): string {
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let value = bytes;
  let unitIndex = -1;
  do {
    value /= 1024;
    unitIndex += 1;
  } while (value >= 1024 && unitIndex < units.length - 1);
  return `${value.toFixed(value >= 10 ? 0 : 1)} ${units[unitIndex]}`;
}
