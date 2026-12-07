import "@testing-library/jest-dom";

// jsdom does not implement matchMedia; polyfill a "no preference" stub so
// components that read prefers-reduced-motion (or other media queries)
// don't crash under test.
if (typeof window.matchMedia !== "function") {
  window.matchMedia = (query: string) => ({
    matches: false,
    media: query,
    onchange: null,
    addListener: () => {},
    removeListener: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    dispatchEvent: () => false,
  }) as unknown as MediaQueryList;
}
