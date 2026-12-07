import { render, screen } from "@testing-library/react";
import App from "./App";

test("renders the admin placeholder heading", () => {
  render(<App />);
  expect(
    screen.getByRole("heading", { name: /soul-server admin/i }),
  ).toBeInTheDocument();
});
