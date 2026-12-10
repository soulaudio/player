import { expect, test } from "vitest";
import { formatBytes } from "./format";

test("formatBytes renders bytes below 1024 with a B suffix", () => {
  expect(formatBytes(0)).toBe("0 B");
  expect(formatBytes(512)).toBe("512 B");
});

test("formatBytes renders IEC binary units at each threshold", () => {
  expect(formatBytes(1024)).toBe("1.0 KiB");
  expect(formatBytes(5_242_880)).toBe("5.0 MiB");
  expect(formatBytes(2 * 1024 * 1024 * 1024)).toBe("2.0 GiB");
});
