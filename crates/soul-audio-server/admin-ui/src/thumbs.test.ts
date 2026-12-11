import { expect, test } from "vitest";
import { snapThumbSize } from "./thumbs";

test("snaps a requested width to the nearest ladder rung", () => {
  // A 176px tile on a 1x display wants the lighter 128, not 256.
  expect(snapThumbSize(176)).toBe(128);
  // The same tile on a 2x display (352 device px) stays crisp at 256.
  expect(snapThumbSize(352)).toBe(256);
  // Exact rungs map to themselves.
  expect(snapThumbSize(256)).toBe(256);
  expect(snapThumbSize(512)).toBe(512);
  // Very large tiles cap at the top rung.
  expect(snapThumbSize(2000)).toBe(1024);
});

test("falls back to 256 for an unmeasured or invalid width", () => {
  expect(snapThumbSize(0)).toBe(256);
  expect(snapThumbSize(-10)).toBe(256);
  expect(snapThumbSize(Number.NaN)).toBe(256);
});
