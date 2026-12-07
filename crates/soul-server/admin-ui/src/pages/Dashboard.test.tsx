import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { ApiError, AuthRequiredError } from "../api";

const apiCommandMock = vi.fn();

vi.mock("../api", async () => {
  const actual = await vi.importActual<typeof import("../api")>("../api");
  return {
    ...actual,
    apiCommand: (...args: unknown[]) => apiCommandMock(...args),
  };
});

import Dashboard from "./Dashboard";

beforeEach(() => {
  apiCommandMock.mockReset();
});

test("renders version, counts, and metrics from the status command", async () => {
  apiCommandMock.mockResolvedValueOnce({
    output: "status",
    version: "0.5.1",
    user_count: 4,
    root_count: 2,
    metrics: { uptime_secs: 3725, v0_requests: 128, bytes_served: 5_242_880 },
  });

  render(<Dashboard />);

  await waitFor(() => expect(screen.getByText("0.5.1")).toBeInTheDocument());
  expect(screen.getByText("4")).toBeInTheDocument();
  expect(screen.getByText("2")).toBeInTheDocument();
  expect(screen.getByText("1h 2m 5s")).toBeInTheDocument();
  expect(screen.getByText("128")).toBeInTheDocument();
  expect(screen.getByText(/5(\.0)? MiB/)).toBeInTheDocument();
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

  await waitFor(() => expect(screen.getByText("0.5.1")).toBeInTheDocument());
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
  await waitFor(() => expect(screen.getByText("0.5.1")).toBeInTheDocument());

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
