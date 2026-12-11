import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { ApiError } from "../api";

const apiCommandMock = vi.fn();

vi.mock("../api", async () => {
  const actual = await vi.importActual<typeof import("../api")>("../api");
  return {
    ...actual,
    apiCommand: (...args: unknown[]) => apiCommandMock(...args),
  };
});

import UserForm from "./UserForm";

beforeEach(() => {
  apiCommandMock.mockReset();
});

test("add mode submits user_add with the name, password, and picked caps", async () => {
  apiCommandMock.mockResolvedValueOnce({
    output: "user_created",
    id: 9,
    name: "newperson",
    caps: ["*"],
  });
  const onSuccess = vi.fn();
  const onCancel = vi.fn();

  render(<UserForm mode="add" onSuccess={onSuccess} onCancel={onCancel} />);

  fireEvent.change(screen.getByLabelText(/^name$/i), {
    target: { value: "newperson" },
  });
  fireEvent.change(screen.getByLabelText(/^password$/i), {
    target: { value: "a-strong-password" },
  });
  // Pick a non-default role so the test proves caps actually flow through
  // from the CapabilityPicker, not just the form's ["stream"] default.
  fireEvent.click(screen.getByRole("radio", { name: "Admin" }));
  fireEvent.click(screen.getByRole("button", { name: /^add user$/i }));

  await waitFor(() => expect(onSuccess).toHaveBeenCalledTimes(1));
  expect(apiCommandMock).toHaveBeenCalledWith({
    command: "user_add",
    name: "newperson",
    password: "a-strong-password",
    caps: ["*"],
  });
  expect(onCancel).not.toHaveBeenCalled();
});

test("a server 4xx (e.g. a guard rejection) renders the returned error message inline", async () => {
  apiCommandMock.mockRejectedValueOnce(
    new ApiError(409, "The first user must keep administrator access."),
  );
  const onSuccess = vi.fn();

  render(<UserForm mode="add" onSuccess={onSuccess} onCancel={vi.fn()} />);

  fireEvent.change(screen.getByLabelText(/^name$/i), {
    target: { value: "newperson" },
  });
  fireEvent.change(screen.getByLabelText(/^password$/i), {
    target: { value: "a-strong-password" },
  });
  fireEvent.click(screen.getByRole("button", { name: /^add user$/i }));

  await waitFor(() =>
    expect(screen.getByRole("alert")).toHaveTextContent(
      /the first user must keep administrator access/i,
    ),
  );
  expect(onSuccess).not.toHaveBeenCalled();
});

test("edit mode shows the name read-only, prefills caps, and submits user_set_caps with the id", async () => {
  apiCommandMock.mockResolvedValueOnce({ output: "done" });
  const onSuccess = vi.fn();

  render(
    <UserForm
      mode="edit"
      user={{ id: 42, name: "uploader", caps: ["stream", "library:upload"] }}
      onSuccess={onSuccess}
      onCancel={vi.fn()}
    />,
  );

  // The name is shown, but not as an editable field.
  expect(screen.getByText("uploader")).toBeInTheDocument();
  expect(screen.queryByLabelText(/^name$/i)).not.toBeInTheDocument();
  expect(screen.queryByLabelText(/^password$/i)).not.toBeInTheDocument();
  // The existing caps match the Uploader preset exactly.
  expect(screen.getByRole("radio", { name: "Uploader" })).toHaveAttribute(
    "aria-checked",
    "true",
  );

  fireEvent.click(screen.getByRole("button", { name: /save capabilities/i }));

  await waitFor(() => expect(onSuccess).toHaveBeenCalledTimes(1));
  expect(apiCommandMock).toHaveBeenCalledWith({
    command: "user_set_caps",
    id: 42,
    caps: ["stream", "library:upload"],
  });
});

test("Cancel calls onCancel without submitting", () => {
  const onCancel = vi.fn();

  render(<UserForm mode="add" onSuccess={vi.fn()} onCancel={onCancel} />);
  fireEvent.click(screen.getByRole("button", { name: /^cancel$/i }));

  expect(onCancel).toHaveBeenCalledTimes(1);
  expect(apiCommandMock).not.toHaveBeenCalled();
});
