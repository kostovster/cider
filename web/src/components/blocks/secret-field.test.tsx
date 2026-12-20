import { describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";

import { SecretField } from "@/components/blocks/secret-field";
import { classesOf, expectText, surfaceOf } from "@/test/contrast";

describe("SecretField", () => {
  it("shows the secret set badge at AA and the keep-current placeholder when hasSecret", () => {
    function Harness() {
      const [value, setValue] = useState("");
      return (
        <SecretField name="api_key" label="API key" hasSecret value={value} onChange={setValue} />
      );
    }
    render(<Harness />);
    const badge = screen.getByText("Secret set");
    expect(badge).toBeInTheDocument();
    expectText("secret set badge", classesOf(badge), surfaceOf(badge));
    expect(screen.getByPlaceholderText("Leave blank to keep current")).toBeInTheDocument();
    expect(screen.getByText("Leave blank to keep the saved key")).toBeInTheDocument();
  });

  it("ties the keep-the-saved-key hint to the input", () => {
    render(<SecretField name="api_key" label="API key" hasSecret value="" onChange={() => {}} />);

    expect(screen.getByLabelText("API key")).toHaveAccessibleDescription(
      "Leave blank to keep the saved key",
    );
  });

  it("hides the badge for a new connection (no stored secret)", () => {
    function Harness() {
      const [value, setValue] = useState("");
      return (
        <SecretField
          name="api_key"
          label="API key"
          hasSecret={false}
          value={value}
          onChange={setValue}
        />
      );
    }
    render(<Harness />);
    expect(screen.queryByText("Secret set")).not.toBeInTheDocument();
    expect(screen.queryByText("Leave blank to keep the saved key")).not.toBeInTheDocument();
  });

  it("toggles the value with a text Reveal/Hide button and renders revealed in mono", async () => {
    function Harness() {
      const [value, setValue] = useState("topsecret");
      return (
        <SecretField name="api_key" label="API key" hasSecret value={value} onChange={setValue} />
      );
    }
    render(<Harness />);
    const input = screen.getByLabelText("API key") as HTMLInputElement;
    expect(input.type).toBe("password");
    expect(input).not.toHaveClass("font-mono");

    const toggle = screen.getByRole("button", { name: "Reveal" });
    await userEvent.click(toggle);

    expect(input.type).toBe("text");
    expect(input).toHaveClass("font-mono");
    expect(screen.getByRole("button", { name: "Hide" })).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Hide" }));
    expect(input.type).toBe("password");
    expect(input).not.toHaveClass("font-mono");
  });

  it("disables Reveal when a secret is stored but nothing is typed, and re-enables it on input", async () => {
    function Harness() {
      const [value, setValue] = useState("");
      return (
        <SecretField name="api_key" label="API key" hasSecret value={value} onChange={setValue} />
      );
    }
    render(<Harness />);
    const input = screen.getByLabelText("API key") as HTMLInputElement;
    const toggle = screen.getByRole("button", { name: "Reveal" });
    expect(toggle).toBeDisabled();
    expect(input.type).toBe("password");

    await userEvent.type(input, "typed-secret");
    expect(toggle).toBeEnabled();

    await userEvent.click(toggle);
    expect(input.type).toBe("text");
    expect(input.value).toBe("typed-secret");
    expect(screen.getByRole("button", { name: "Hide" })).toBeInTheDocument();
  });
});
