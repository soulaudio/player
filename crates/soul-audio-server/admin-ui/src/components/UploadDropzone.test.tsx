import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { ApiError } from "../api";

const uploadFileMock = vi.fn();
const rescanMock = vi.fn();

vi.mock("../api", async () => {
  const actual = await vi.importActual<typeof import("../api")>("../api");
  return {
    ...actual,
    uploadFile: (...args: unknown[]) => uploadFileMock(...args),
    rescanLibrary: () => rescanMock(),
  };
});

import UploadDropzone from "./UploadDropzone";

function makeFile(name = "track.flac", size = 1024): File {
  return new File([new Uint8Array(size)], name, { type: "audio/flac" });
}

beforeEach(() => {
  uploadFileMock.mockReset();
  rescanMock.mockReset();
  rescanMock.mockResolvedValue(99);
});

test("picking a file via the input shows a progress row and calls uploadFile", async () => {
  uploadFileMock.mockImplementation(
    () => new Promise(() => {}), // never resolves; just inspecting the queued/uploading state
  );
  render(<UploadDropzone roots={null} />);

  const file = makeFile("one.flac");
  fireEvent.change(screen.getByLabelText(/choose files to upload/i), {
    target: { files: [file] },
  });

  expect(await screen.findByText("one.flac")).toBeInTheDocument();
  expect(screen.getByRole("progressbar", { name: /uploading one\.flac/i })).toBeInTheDocument();
  expect(uploadFileMock).toHaveBeenCalledWith(file, undefined, expect.any(Function), undefined, false);
});

test("dropping a file shows a progress row and calls uploadFile", async () => {
  uploadFileMock.mockImplementation(() => new Promise(() => {}));
  render(<UploadDropzone roots={null} />);

  const file = makeFile("dropped.flac");
  fireEvent.drop(screen.getByTestId("upload-dropzone"), {
    dataTransfer: { files: [file] },
  });

  expect(await screen.findByText("dropped.flac")).toBeInTheDocument();
  expect(uploadFileMock).toHaveBeenCalledWith(file, undefined, expect.any(Function), undefined, false);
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
  fireEvent.change(screen.getByLabelText(/choose files to upload/i), {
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
  fireEvent.change(screen.getByLabelText(/choose files to upload/i), {
    target: { files: [file] },
  });

  await waitFor(() =>
    expect(screen.getByText("/mnt/music/one.flac")).toBeInTheDocument(),
  );
});

test("a failed upload renders the server's error message", async () => {
  uploadFileMock.mockRejectedValue(new ApiError(413, "file too large"));
  render(<UploadDropzone roots={null} />);

  const file = makeFile("huge.wav");
  fireEvent.change(screen.getByLabelText(/choose files to upload/i), {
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
  fireEvent.change(screen.getByLabelText(/choose files to upload/i), {
    target: { files: [file] },
  });

  await screen.findByText("choose-root.flac");
  expect(uploadFileMock).toHaveBeenCalledWith(file, "/mnt/flac", expect.any(Function), undefined, false);
});

test("a queued upload keeps the target root selected when it was enqueued, not a later select change", async () => {
  // Fill both concurrency slots with batch A (root = /mnt/music), then
  // change the select twice around enqueuing batch B while the slots are
  // still busy, so batch B's file sits in the queue. It should start with
  // the root that was selected at the moment it was dropped (/mnt/flac),
  // not whatever the select reads when a slot finally frees up
  // (/mnt/music again).
  const resolvers: Array<(value: { path: string; index_version: number | null }) => void> = [];
  uploadFileMock.mockImplementation(
    () =>
      new Promise((resolve) => {
        resolvers.push(resolve);
      }),
  );
  render(<UploadDropzone roots={["/mnt/music", "/mnt/flac"]} />);

  const fileA1 = makeFile("a1.flac");
  const fileA2 = makeFile("a2.flac");
  fireEvent.change(screen.getByLabelText(/choose files to upload/i), {
    target: { files: [fileA1, fileA2] },
  });
  await screen.findByText("a1.flac");
  await screen.findByText("a2.flac");
  expect(uploadFileMock).toHaveBeenCalledWith(fileA1, "/mnt/music", expect.any(Function), undefined, false);
  expect(uploadFileMock).toHaveBeenCalledWith(fileA2, "/mnt/music", expect.any(Function), undefined, false);

  // Both slots are now busy (2 unresolved uploads). Switch the select to
  // /mnt/flac, drop a third file (it queues behind the full slots, so it
  // should snapshot /mnt/flac now), then switch back to /mnt/music before
  // a slot frees up.
  fireEvent.change(screen.getByLabelText(/upload to/i), { target: { value: "/mnt/flac" } });

  const fileB = makeFile("b.flac");
  fireEvent.change(screen.getByLabelText(/choose files to upload/i), {
    target: { files: [fileB] },
  });
  await screen.findByText("b.flac");
  expect(uploadFileMock).toHaveBeenCalledTimes(2); // fileB is still queued, not started

  fireEvent.change(screen.getByLabelText(/upload to/i), { target: { value: "/mnt/music" } });

  // Free a slot: resolve fileA1's upload, which drains the queue and
  // starts fileB.
  await act(async () => {
    resolvers[0]({ path: "/mnt/music/a1.flac", index_version: 1 });
    await Promise.resolve();
  });

  await waitFor(() => expect(uploadFileMock).toHaveBeenCalledTimes(3));
  expect(uploadFileMock).toHaveBeenCalledWith(fileB, "/mnt/flac", expect.any(Function), undefined, false);
});

test("an oversized file shows a soft note but is still uploaded", async () => {
  uploadFileMock.mockImplementation(() => new Promise(() => {}));
  render(<UploadDropzone roots={null} />);

  const bigFile = makeFile("big.wav", 10);
  Object.defineProperty(bigFile, "size", { value: 2 * 1024 * 1024 * 1024 + 1 });

  fireEvent.change(screen.getByLabelText(/choose files to upload/i), {
    target: { files: [bigFile] },
  });

  await screen.findByText("big.wav");
  expect(screen.getByText(/over 2 gib/i)).toBeInTheDocument();
  expect(uploadFileMock).toHaveBeenCalledWith(bigFile, undefined, expect.any(Function), undefined, false);
});

test("picking a folder uploads files under their relative subpath, skips junk, and rescans once", async () => {
  uploadFileMock.mockResolvedValue({ path: "/mnt/music/Album/01.flac", index_version: null });
  render(<UploadDropzone roots={null} />);

  const audio = makeFile("01.flac");
  Object.defineProperty(audio, "webkitRelativePath", { value: "Album/01.flac" });
  const cover = makeFile("cover.jpg");
  Object.defineProperty(cover, "webkitRelativePath", { value: "Album/cover.jpg" });
  const junk = makeFile("notes.txt");
  Object.defineProperty(junk, "webkitRelativePath", { value: "Album/notes.txt" });

  fireEvent.change(screen.getByLabelText(/choose a folder to upload/i), {
    target: { files: [audio, cover, junk] },
  });

  // The row label carries the folder-relative path.
  await screen.findByText("Album/01.flac");
  // Audio + cover upload under their subpath with rescan deferred; .txt is
  // filtered client-side, so exactly two uploads run.
  expect(uploadFileMock).toHaveBeenCalledWith(audio, undefined, expect.any(Function), "Album", false);
  expect(uploadFileMock).toHaveBeenCalledWith(cover, undefined, expect.any(Function), "Album", false);
  expect(uploadFileMock).toHaveBeenCalledTimes(2);

  // Both land, the batch drains, and exactly one rescan runs for the whole drop.
  await waitFor(() => expect(rescanMock).toHaveBeenCalledTimes(1));
  expect(await screen.findByText(/index v99/i)).toBeInTheDocument();
});
