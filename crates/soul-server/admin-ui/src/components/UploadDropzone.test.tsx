import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { ApiError } from "../api";

const uploadFileMock = vi.fn();

vi.mock("../api", async () => {
  const actual = await vi.importActual<typeof import("../api")>("../api");
  return {
    ...actual,
    uploadFile: (...args: unknown[]) => uploadFileMock(...args),
  };
});

import UploadDropzone from "./UploadDropzone";

function makeFile(name = "track.flac", size = 1024): File {
  return new File([new Uint8Array(size)], name, { type: "audio/flac" });
}

beforeEach(() => {
  uploadFileMock.mockReset();
});

test("picking a file via the input shows a progress row and calls uploadFile", async () => {
  uploadFileMock.mockImplementation(
    () => new Promise(() => {}), // never resolves; just inspecting the queued/uploading state
  );
  render(<UploadDropzone roots={null} />);

  const file = makeFile("one.flac");
  fireEvent.change(screen.getByLabelText(/choose audio files to upload/i), {
    target: { files: [file] },
  });

  expect(await screen.findByText("one.flac")).toBeInTheDocument();
  expect(screen.getByRole("progressbar", { name: /uploading one\.flac/i })).toBeInTheDocument();
  expect(uploadFileMock).toHaveBeenCalledWith(file, undefined, expect.any(Function));
});

test("dropping a file shows a progress row and calls uploadFile", async () => {
  uploadFileMock.mockImplementation(() => new Promise(() => {}));
  render(<UploadDropzone roots={null} />);

  const file = makeFile("dropped.flac");
  fireEvent.drop(screen.getByTestId("upload-dropzone"), {
    dataTransfer: { files: [file] },
  });

  expect(await screen.findByText("dropped.flac")).toBeInTheDocument();
  expect(uploadFileMock).toHaveBeenCalledWith(file, undefined, expect.any(Function));
});

test("a progress callback updates the progressbar's value", async () => {
  let reportProgress: ((fraction: number) => void) | undefined;
  uploadFileMock.mockImplementation(
    (_file: File, _root: string | undefined, onProgress: (fraction: number) => void) => {
      reportProgress = onProgress;
      return new Promise(() => {});
    },
  );
  render(<UploadDropzone roots={null} />);

  const file = makeFile("partial.flac");
  fireEvent.change(screen.getByLabelText(/choose audio files to upload/i), {
    target: { files: [file] },
  });
  await screen.findByText("partial.flac");

  act(() => {
    reportProgress?.(0.42);
  });

  await waitFor(() =>
    expect(screen.getByRole("progressbar", { name: /uploading partial\.flac/i })).toHaveAttribute(
      "aria-valuenow",
      "42",
    ),
  );
});

test("a successful upload renders the stored path and index version", async () => {
  uploadFileMock.mockResolvedValue({ path: "/mnt/music/one.flac", index_version: 12 });
  render(<UploadDropzone roots={null} />);

  const file = makeFile("one.flac");
  fireEvent.change(screen.getByLabelText(/choose audio files to upload/i), {
    target: { files: [file] },
  });

  await waitFor(() =>
    expect(screen.getByText("/mnt/music/one.flac")).toBeInTheDocument(),
  );
  expect(screen.getByText(/index v12/i)).toBeInTheDocument();
});

test("a failed upload renders the server's error message", async () => {
  uploadFileMock.mockRejectedValue(new ApiError(413, "file too large"));
  render(<UploadDropzone roots={null} />);

  const file = makeFile("huge.wav");
  fireEvent.change(screen.getByLabelText(/choose audio files to upload/i), {
    target: { files: [file] },
  });

  await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent(/file too large/i));
});

test("the target-root select appears only when a non-empty roots list is passed (library:manage)", () => {
  const { rerender } = render(<UploadDropzone roots={null} />);
  expect(screen.queryByLabelText(/upload to/i)).not.toBeInTheDocument();

  rerender(<UploadDropzone roots={[]} />);
  expect(screen.queryByLabelText(/upload to/i)).not.toBeInTheDocument();

  rerender(<UploadDropzone roots={["/mnt/music", "/mnt/flac"]} />);
  const select = screen.getByLabelText(/upload to/i);
  expect(select).toBeInTheDocument();
  expect(screen.getByRole("option", { name: "/mnt/music" })).toBeInTheDocument();
  expect(screen.getByRole("option", { name: "/mnt/flac" })).toBeInTheDocument();
});

test("uploads pass the selected target root through to uploadFile", async () => {
  uploadFileMock.mockImplementation(() => new Promise(() => {}));
  render(<UploadDropzone roots={["/mnt/music", "/mnt/flac"]} />);

  fireEvent.change(screen.getByLabelText(/upload to/i), {
    target: { value: "/mnt/flac" },
  });

  const file = makeFile("choose-root.flac");
  fireEvent.change(screen.getByLabelText(/choose audio files to upload/i), {
    target: { files: [file] },
  });

  await screen.findByText("choose-root.flac");
  expect(uploadFileMock).toHaveBeenCalledWith(file, "/mnt/flac", expect.any(Function));
});

test("an oversized file shows a soft note but is still uploaded", async () => {
  uploadFileMock.mockImplementation(() => new Promise(() => {}));
  render(<UploadDropzone roots={null} />);

  const bigFile = makeFile("big.wav", 10);
  Object.defineProperty(bigFile, "size", { value: 2 * 1024 * 1024 * 1024 + 1 });

  fireEvent.change(screen.getByLabelText(/choose audio files to upload/i), {
    target: { files: [bigFile] },
  });

  await screen.findByText("big.wav");
  expect(screen.getByText(/over 2 gib/i)).toBeInTheDocument();
  expect(uploadFileMock).toHaveBeenCalledWith(bigFile, undefined, expect.any(Function));
});
