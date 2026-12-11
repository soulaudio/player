import { fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { beforeEach, expect, test, vi } from "vitest";
import type { Capability } from "../types";
import CapabilityPicker from "./CapabilityPicker";

let onChangeMock = vi.fn();

/**
 * CapabilityPicker is a controlled component (`value`/`onChange`); this
 * harness plays the role the real caller (UserForm) plays, so interactions
 * actually move the picker through its states across clicks instead of
 * testing against a frozen `value` prop.
 */
function Harness({ initial }: { initial: Capability[] }) {
  const [caps, setCaps] = useState<Capability[]>(initial);
  return (
    <CapabilityPicker
      value={caps}
      onChange={(next) => {
        onChangeMock(next);
        setCaps(next);
      }}
    />
  );
}

function escapeRegExp(literal: string): string {
  return literal.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** Finds a capability's checkbox by its (unique) literal wire token. */
function capCheckbox(hint: string) {
  return screen.getByRole("checkbox", { name: new RegExp(escapeRegExp(hint), "i") });
}

beforeEach(() => {
  onChangeMock = vi.fn();
});

test("selecting the Admin preset emits exactly [*]", () => {
  render(<Harness initial={["stream"]} />);

  fireEvent.click(screen.getByRole("radio", { name: "Admin" }));

  expect(onChangeMock).toHaveBeenCalledWith(["*"]);
});

test("selecting the Uploader preset emits exactly stream + library:upload", () => {
  render(<Harness initial={["stream"]} />);

  fireEvent.click(screen.getByRole("radio", { name: "Uploader" }));

  expect(onChangeMock).toHaveBeenCalledWith(["stream", "library:upload"]);
});

test("selecting the Member preset emits exactly [stream]", () => {
  render(<Harness initial={["*"]} />);

  fireEvent.click(screen.getByRole("radio", { name: "Member" }));

  expect(onChangeMock).toHaveBeenCalledWith(["stream"]);
});

test("a preset is selected by default and no checkboxes are shown", () => {
  render(<Harness initial={["stream"]} />);

  expect(screen.getByRole("radio", { name: "Member" })).toHaveAttribute(
    "aria-checked",
    "true",
  );
  expect(screen.queryByRole("checkbox")).not.toBeInTheDocument();
});

test("selecting Custom reveals all five capability checkboxes without changing the value", () => {
  render(<Harness initial={["stream"]} />);

  fireEvent.click(screen.getByRole("radio", { name: "Custom" }));

  expect(screen.getAllByRole("checkbox")).toHaveLength(5);
  expect(onChangeMock).not.toHaveBeenCalled();
  expect(capCheckbox("stream")).toBeChecked();
  expect(capCheckbox("library:upload")).not.toBeChecked();
});

test("picking a preset first pre-checks the matching boxes once Custom is revealed", () => {
  render(<Harness initial={["stream", "library:upload"]} />);

  fireEvent.click(screen.getByRole("radio", { name: "Custom" }));

  expect(capCheckbox("stream")).toBeChecked();
  expect(capCheckbox("library:upload")).toBeChecked();
  expect(capCheckbox("library:manage")).not.toBeChecked();
  expect(capCheckbox("users:manage")).not.toBeChecked();
  expect(capCheckbox("*")).not.toBeChecked();
});

test("editing a box emits the updated set and keeps Custom selected", () => {
  render(<Harness initial={["stream"]} />);
  fireEvent.click(screen.getByRole("radio", { name: "Custom" }));

  fireEvent.click(capCheckbox("library:upload"));

  expect(onChangeMock).toHaveBeenCalledWith(["stream", "library:upload"]);
  expect(screen.getByRole("radio", { name: "Custom" })).toHaveAttribute(
    "aria-checked",
    "true",
  );
});

test("a checkbox edit that happens to reproduce another preset's exact set still shows Custom, not that preset", () => {
  render(<Harness initial={["stream", "library:upload"]} />); // the Uploader preset's set
  fireEvent.click(screen.getByRole("radio", { name: "Custom" }));

  // Unchecking library:upload leaves exactly [stream], the Member preset's set.
  fireEvent.click(capCheckbox("library:upload"));

  expect(onChangeMock).toHaveBeenCalledWith(["stream"]);
  expect(screen.getByRole("radio", { name: "Custom" })).toHaveAttribute(
    "aria-checked",
    "true",
  );
  expect(screen.getByRole("radio", { name: "Member" })).toHaveAttribute(
    "aria-checked",
    "false",
  );
});

test("checking the wildcard visually supersedes and disables the other checkboxes", () => {
  render(<Harness initial={["stream"]} />);
  fireEvent.click(screen.getByRole("radio", { name: "Custom" }));

  fireEvent.click(capCheckbox("*"));

  expect(onChangeMock).toHaveBeenCalledWith(["stream", "*"]);
  expect(capCheckbox("stream")).toBeDisabled();
  expect(capCheckbox("library:manage")).toBeDisabled();
  expect(
    screen.getByText(/administrator supersedes every other capability/i),
  ).toBeInTheDocument();
});

test("unchecking the wildcard re-enables the other checkboxes", () => {
  render(<Harness initial={["*"]} />);
  fireEvent.click(screen.getByRole("radio", { name: "Custom" }));
  expect(capCheckbox("stream")).toBeDisabled();

  fireEvent.click(capCheckbox("*"));

  expect(onChangeMock).toHaveBeenCalledWith([]);
  expect(capCheckbox("stream")).not.toBeDisabled();
});
