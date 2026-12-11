import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { ApiError, AuthRequiredError } from "../api";

const apiCommandMock = vi.fn();
const getLibraryStatsMock = vi.fn();

vi.mock("../api", async () => {
  const actual = await vi.importActual<typeof import("../api")>("../api");
  return {
    ...actual,
    apiCommand: (...args: unknown[]) => apiCommandMock(...args),
    getLibraryStats: () => getLibraryStatsMock(),
  };
});

import Dashboard from "./Dashboard";

const STATS = {
  track_count: 1200,
  album_count: 97,
  artist_count: 42,
  genre_count: 11,
  total_duration_secs: 7200,
  index_version: 3,
};

beforeEach(() => {
  apiCommandMock.mockReset();
  getLibraryStatsMock.mockReset();
  // A good default so the dashboard's parallel stats fetch always resolves;
  // individual tests override only what they are exercising.
  getLibraryStatsMock.mockResolvedValue(STATS);
});

test("renders usage and operations stats", async () => {
  apiCommandMock.mockResolvedValueOnce({
    output: "status",
    version: "0.5.1",
    user_count: 4,
    root_count: 2,
    metrics: { uptime_secs: 3725, v0_requests: 128, bytes_served: 5_242_880 },
  });

  render(<Dashboard />);

  await waitFor(() => expect(screen.getByText("Users")).toBeInTheDocument());
  // The two groups.
  expect(screen.getByText("Usage")).toBeInTheDocument();
  expect(screen.getByText("Operations")).toBeInTheDocument();
  // Operations (server status).
  expect(screen.getByText("4")).toBeInTheDocument();
  expect(screen.getByText("2")).toBeInTheDocument();
  expect(screen.getByText("1h 2m 5s")).toBeInTheDocument();
  expect(screen.getByText("0.5.1")).toBeInTheDocument();
  // Usage (served metrics + library content).
  expect(screen.getByText("128")).toBeInTheDocument();
  expect(screen.getByText(/5(\.0)? MiB/)).toBeInTheDocument();
  expect(screen.getByText("Tracks")).toBeInTheDocument();
  expect(screen.getByText("97")).toBeInTheDocument();
  expect(screen.getByText("2h 0m")).toBeInTheDocument();
});

test("renders n/a for a null root count and hides metric cards when metrics is null", async () => {
  apiCommandMock.mockResolvedValueOnce({
    output: "status",
    version: "0.5.1",
    user_count: 1,
    root_count: null,
    metrics: null,
  });

  render(<Dashboard />);

  await waitFor(() => expect(screen.getByText("Users")).toBeInTheDocument());
  expect(screen.getByText("n/a")).toBeInTheDocument();
  expect(screen.queryByText(/uptime/i)).not.toBeInTheDocument();
});

test("rescan posts the command, surfaces the new index version, and refetches status", async () => {
  apiCommandMock
    .mockResolvedValueOnce({
      output: "status",
      version: "0.5.1",
      user_count: 1,
      root_count: 1,
      metrics: null,
    })
    .mockResolvedValueOnce({ output: "rescanned", index_version: 7 })
    .mockResolvedValueOnce({
      output: "status",
      version: "0.5.1",
      user_count: 1,
      root_count: 1,
      metrics: null,
    });

  render(<Dashboard />);
  await waitFor(() => expect(screen.getByText("Users")).toBeInTheDocument());

  fireEvent.click(screen.getByRole("button", { name: /rescan library/i }));

  await waitFor(() =>
    expect(screen.getByText(/index v7/i)).toBeInTheDocument(),
  );
  expect(apiCommandMock).toHaveBeenNthCalledWith(2, { command: "rescan" });
  expect(apiCommandMock).toHaveBeenCalledTimes(3);
});

test("a 403 from the status command renders an error message, not a crash", async () => {
  apiCommandMock.mockRejectedValueOnce(new ApiError(403, "forbidden"));

  render(<Dashboard />);

  await waitFor(() =>
    expect(screen.getByRole("alert")).toHaveTextContent(/forbidden/i),
  );
});

test("an AuthRequiredError is swallowed quietly instead of rendering an error", async () => {
  apiCommandMock.mockRejectedValueOnce(new AuthRequiredError());

  render(<Dashboard />);

  await waitFor(() =>
    expect(screen.queryByText(/loading status/i)).not.toBeInTheDocument(),
  );
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});
