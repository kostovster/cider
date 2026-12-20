import { describe, expect, it, vi } from "vitest";
import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Link, Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";

import { ChangePasswordForm } from "@/components/blocks/change-password-form";
import { useUnsavedChanges } from "@/components/primitives/unsaved-changes";
import { api, ApiError } from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { apiError } from "@/test/fixtures";

type User = ReturnType<typeof userEvent.setup>;

const isUnauthorized = (err: unknown) => err instanceof ApiError && err.status === 401;

function DirtySources() {
  const { dirty } = useUnsavedChanges();
  return <output aria-label="Dirty sources">{JSON.stringify(dirty)}</output>;
}

function stubPasswordChange(
  respond: () => Response | Promise<Response> = () => new HttpResponse(null, { status: 200 }),
) {
  const bodies: unknown[] = [];
  server.use(
    http.post("/api/me/password", async ({ request }) => {
      bodies.push(await request.json());
      return respond();
    }),
  );
  return bodies;
}

function renderForm() {
  const onChanged = vi.fn();
  renderWithProviders(
    <Routes>
      <Route
        path="/account"
        element={
          <>
            <ChangePasswordForm
              submit={(body) => api.changePassword(body)}
              isAuthError={isUnauthorized}
              onChanged={onChanged}
            />
            <Link to="/elsewhere">Leave</Link>
            <DirtySources />
          </>
        }
      />
      <Route path="/elsewhere" element={<p>Elsewhere</p>} />
    </Routes>,
    ["/account"],
  );
  return onChanged;
}

async function fill(user: User, current: string, next: string, confirm: string) {
  await user.type(screen.getByLabelText("Current password"), current);
  await user.type(screen.getByLabelText("New password"), next);
  await user.type(screen.getByLabelText("Confirm new password"), confirm);
}

const submitButton = () => screen.getByRole("button", { name: "Change password" });

describe("ChangePasswordForm", () => {
  it("says beside the button that the change signs out every device", () => {
    renderForm();
    expect(screen.getByText("Signs you out on every device")).toBeInTheDocument();
    expect(submitButton()).toBeEnabled();
  });

  it("requires the current and the new password", async () => {
    const user = userEvent.setup();
    const bodies = stubPasswordChange();
    renderForm();

    await user.click(submitButton());

    expect(await screen.findByText("Enter your current password")).toBeInTheDocument();
    expect(screen.getByText("Enter a new password")).toBeInTheDocument();
    expect(bodies, "an invalid form sends no request").toEqual([]);
  });

  it("rejects a confirmation that does not match the new password", async () => {
    const user = userEvent.setup();
    const bodies = stubPasswordChange();
    renderForm();

    await fill(user, "old-pass", "new-pass-1", "new-pass-2");
    await user.click(submitButton());

    expect(await screen.findByText("The passwords do not match")).toBeInTheDocument();
    expect(bodies, "an invalid form sends no request").toEqual([]);
  });

  it("rejects a new password equal to the current one", async () => {
    const user = userEvent.setup();
    const bodies = stubPasswordChange();
    renderForm();

    await fill(user, "same-pass", "same-pass", "same-pass");
    await user.click(submitButton());

    expect(
      await screen.findByText("The new password must differ from the current one"),
    ).toBeInTheDocument();
    expect(bodies, "an invalid form sends no request").toEqual([]);
  });

  it("clears the mismatch once the new password is corrected to match", async () => {
    const user = userEvent.setup();
    stubPasswordChange();
    renderForm();

    await fill(user, "old-pass", "new-pass-1", "new-pass-2");
    await user.click(submitButton());
    expect(await screen.findByText("The passwords do not match")).toBeInTheDocument();

    await user.clear(screen.getByLabelText("New password"));
    await user.type(screen.getByLabelText("New password"), "new-pass-2");

    await vi.waitFor(() =>
      expect(screen.queryByText("The passwords do not match")).not.toBeInTheDocument(),
    );
    expect(screen.getByLabelText("Confirm new password")).toHaveAttribute("aria-invalid", "false");
  });

  it("clears the same-as-current error once the current password is corrected", async () => {
    const user = userEvent.setup();
    stubPasswordChange();
    renderForm();

    await fill(user, "same-pass", "same-pass", "same-pass");
    await user.click(submitButton());
    expect(
      await screen.findByText("The new password must differ from the current one"),
    ).toBeInTheDocument();

    await user.type(screen.getByLabelText("Current password"), "-old");

    await vi.waitFor(() =>
      expect(
        screen.queryByText("The new password must differ from the current one"),
      ).not.toBeInTheDocument(),
    );
    expect(screen.getByLabelText("New password")).toHaveAttribute("aria-invalid", "false");
  });

  it("has no length rule and sends only the current and new password", async () => {
    const user = userEvent.setup();
    const bodies = stubPasswordChange();
    const onChanged = renderForm();

    await fill(user, "old-pass", "x", "x");
    await user.click(submitButton());

    await vi.waitFor(() => expect(onChanged).toHaveBeenCalledTimes(1));
    expect(bodies, "the body carries only the current and new password").toEqual([
      { current_password: "old-pass", new_password: "x" },
    ]);
  });

  it("shows a wrong current password on that field", async () => {
    const user = userEvent.setup();
    stubPasswordChange(() => apiError(401, "unauthorized", "invalid credentials"));
    const onChanged = renderForm();

    await fill(user, "wrong-pass", "new-pass", "new-pass");
    await user.click(submitButton());

    expect(await screen.findByText("Current password is incorrect")).toBeInTheDocument();
    expect(screen.getByLabelText("Current password")).toHaveAttribute("aria-invalid", "true");
    expect(screen.getByLabelText("Current password")).toHaveFocus();
    expect(onChanged, "a failed change must not sign the user out").not.toHaveBeenCalled();
  });

  it("shows any other failure without signing out", async () => {
    const user = userEvent.setup();
    stubPasswordChange(() => apiError(500, "internal", "database is locked"));
    const onChanged = renderForm();

    await fill(user, "old-pass", "new-pass", "new-pass");
    await user.click(submitButton());

    expect(await screen.findByRole("alert")).toHaveTextContent("database is locked");
    expect(onChanged, "a failed change must not sign the user out").not.toHaveBeenCalled();
  });

  it("guards unsaved edits as the Password source", async () => {
    const user = userEvent.setup();
    renderForm();

    await user.type(screen.getByLabelText("Current password"), "old-pass");
    expect(
      JSON.parse(screen.getByLabelText("Dirty sources").textContent ?? ""),
      "the form registers under the frozen account.password guard id",
    ).toEqual([{ id: "account.password", label: "Password" }]);
    await user.click(screen.getByRole("link", { name: "Leave" }));

    expect(
      await screen.findByRole("dialog", { name: "Discard unsaved changes?" }),
    ).toHaveTextContent("You have unsaved changes in: Password.");
  });

  it("disables submit and shows progress while the change is in flight", async () => {
    const user = userEvent.setup();
    let answer: () => void = () => undefined;
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    stubPasswordChange(async () => {
      await answered;
      return new HttpResponse(null, { status: 200 });
    });
    const onChanged = renderForm();

    await fill(user, "old-pass", "new-pass", "new-pass");
    await user.click(submitButton());

    expect(await screen.findByRole("button", { name: "Changing password…" })).toBeDisabled();
    answer();
    await vi.waitFor(() => expect(onChanged).toHaveBeenCalledTimes(1));
    expect(submitButton()).toBeEnabled();
  });

  it("resets to clean on success, so leaving afterwards does not prompt", async () => {
    const user = userEvent.setup();
    stubPasswordChange();
    const onChanged = renderForm();

    await fill(user, "old-pass", "new-pass", "new-pass");
    await user.click(submitButton());
    await vi.waitFor(() => expect(onChanged).toHaveBeenCalledTimes(1));

    expect(screen.getByLabelText("Current password")).toHaveValue("");
    expect(screen.getByLabelText("New password")).toHaveValue("");
    expect(screen.getByLabelText("Confirm new password")).toHaveValue("");

    await user.click(screen.getByRole("link", { name: "Leave" }));
    expect(await screen.findByText("Elsewhere")).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });
});
