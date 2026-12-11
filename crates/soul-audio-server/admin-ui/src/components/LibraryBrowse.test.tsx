import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { beforeEach, expect, test, vi } from "vitest";
import type { AlbumSummary, SearchResults } from "../types";

const listAlbumsMock = vi.fn();
const searchLibraryMock = vi.fn();

vi.mock("../api", async () => {
  const actual = await vi.importActual<typeof import("../api")>("../api");
  return {
    ...actual,
    listAlbums: (...args: unknown[]) => listAlbumsMock(...args),
    searchLibrary: (...args: unknown[]) => searchLibraryMock(...args),
    getAlbum: vi.fn(),
    getTrack: vi.fn(),
    fetchCover: vi.fn().mockResolvedValue(null),
  };
});

// jsdom has no ResizeObserver, which the virtualized grid observes; stub it.
class ResizeObserverStub {
  observe() {}
  unobserve() {}
  disconnect() {}
}
globalThis.ResizeObserver =
  ResizeObserverStub as unknown as typeof ResizeObserver;

function renderBrowse() {
  return render(
    <MemoryRouter>
      <LibraryBrowse />
    </MemoryRouter>,
  );
}

import LibraryBrowse from "./LibraryBrowse";

const ALBUM: AlbumSummary = {
  album_key: 1,
  title: "Slam Funk",
  album_artist: "Broke For Free",
  year: 2010,
  track_count: 4,
  has_art: true,
  source_uid: "a1b2",
  album_uid: 3,
};

beforeEach(() => {
  listAlbumsMock.mockReset();
  searchLibraryMock.mockReset();
});

test("loads all albums and does not search when the query is empty", async () => {
  listAlbumsMock.mockResolvedValue([ALBUM]);

  renderBrowse();

  // The virtualized grid needs real layout (clientWidth) to render cards, which
  // jsdom lacks; its rendering is covered by the live/Playwright check. Here we
  // assert the data-fetch behavior: the album list loads, no search fires.
  await waitFor(() => expect(listAlbumsMock).toHaveBeenCalled());
  expect(searchLibraryMock).not.toHaveBeenCalled();
});

test("typing a query runs a grouped search and renders the track results", async () => {
  listAlbumsMock.mockResolvedValue([]);
  const results: SearchResults = {
    query: "funk",
    albums: [],
    artists: [],
    tracks: [
      {
        id: 7,
        title: "The Great",
        artist: "Broke For Free",
        album: "Slam Funk",
        album_artist: "Broke For Free",
        track_no: 3,
        disc_no: 1,
        duration_secs: 357,
        format: "MP3",
      },
    ],
  };
  searchLibraryMock.mockResolvedValue(results);

  renderBrowse();
  fireEvent.change(screen.getByRole("searchbox"), {
    target: { value: "funk" },
  });

  await waitFor(() => expect(searchLibraryMock).toHaveBeenCalledWith("funk", 50));
  await waitFor(() => expect(screen.getByText("The Great")).toBeInTheDocument());
  // 357s renders as 5:57.
  expect(screen.getByText("5:57")).toBeInTheDocument();
});
