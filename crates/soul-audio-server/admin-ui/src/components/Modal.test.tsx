import { fireEvent, render, screen } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import Modal from "./Modal";

test("renders the title and children, and focuses the first field in the content, not the Close button", () => {
  render(
    <Modal title="Add user" onClose={vi.fn()}>
      <input aria-label="Name" />
    </Modal>,
  );

  expect(screen.getByRole("dialog", { name: "Add user" })).toBeInTheDocument();
  expect(screen.getByLabelText("Name")).toHaveFocus();
});

test("Escape closes the dialog", () => {
  const onClose = vi.fn();
  render(
    <Modal title="Add user" onClose={onClose}>
      <input aria-label="Name" />
    </Modal>,
  );

  fireEvent.keyDown(document, { key: "Escape" });

  expect(onClose).toHaveBeenCalledTimes(1);
});

test("clicking the overlay closes the dialog", () => {
  const onClose = vi.fn();
  render(
    <Modal title="Add user" onClose={onClose}>
      <input aria-label="Name" />
    </Modal>,
  );

  fireEvent.click(screen.getByRole("dialog").parentElement as HTMLElement);

  expect(onClose).toHaveBeenCalledTimes(1);
});

test("clicking inside the card does not close the dialog", () => {
  const onClose = vi.fn();
  render(
    <Modal title="Add user" onClose={onClose}>
      <input aria-label="Name" />
    </Modal>,
  );

  fireEvent.click(screen.getByRole("dialog"));

  expect(onClose).not.toHaveBeenCalled();
});

test("the Close button closes the dialog", () => {
  const onClose = vi.fn();
  render(
    <Modal title="Add user" onClose={onClose}>
      <input aria-label="Name" />
    </Modal>,
  );

  fireEvent.click(screen.getByRole("button", { name: /close/i }));

  expect(onClose).toHaveBeenCalledTimes(1);
});
