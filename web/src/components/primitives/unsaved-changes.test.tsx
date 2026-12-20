import { Component, StrictMode, useState, type ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Link, Navigate, Route, Routes, useLocation, useNavigate } from "react-router";

import { renderWithProviders } from "@/test/render";
import { Location } from "@/test/where";
import {
  ForcedNavigate,
  useDirtyRegistration,
  useForcedNavigate,
  useUnsavedChanges,
  type GuardId,
} from "@/components/primitives/unsaved-changes";

const METADATA: GuardId = "plex.plex-server";

function DirtySource({
  id = METADATA,
  label = "Metadata providers",
}: {
  id?: GuardId;
  label?: string;
}) {
  const [edited, setEdited] = useState(false);
  useDirtyRegistration(id, label, edited);
  return (
    <label>
      <input type="checkbox" checked={edited} onChange={(e) => setEdited(e.target.checked)} />
      {`Edit ${label}`}
    </label>
  );
}

function DirtyState() {
  const { hasDirty, isDirty, discardAll } = useUnsavedChanges();
  return (
    <>
      <p data-testid="has-dirty">{String(hasDirty)}</p>
      <p data-testid="metadata-dirty">{String(isDirty(METADATA))}</p>
      <button type="button" onClick={discardAll}>
        Discard all
      </button>
    </>
  );
}

function Page({ children }: { children?: ReactNode }) {
  return (
    <>
      <DirtySource />
      <Link to="/elsewhere">Leave</Link>
      <Location />
      {children}
    </>
  );
}

class Boundary extends Component<{ children: ReactNode }, { message: string | null }> {
  override state: { message: string | null } = { message: null };

  static getDerivedStateFromError(error: Error) {
    return { message: error.message };
  }

  override render() {
    return this.state.message === null ? (
      this.props.children
    ) : (
      <p role="alert">{this.state.message}</p>
    );
  }
}

function unloadIsBlocked(): boolean {
  const event = new Event("beforeunload", { cancelable: true });
  window.dispatchEvent(event);
  return event.defaultPrevented;
}

function location(): string {
  return screen.getByTestId("location").textContent ?? "";
}

function FromProbe() {
  const state: unknown = useLocation().state;
  const from =
    typeof state === "object" && state !== null && "from" in state ? String(state.from) : "";
  return <p data-testid="from">{from}</p>;
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("UnsavedChangesProvider", () => {
  it("blocks a pathname change while dirty and names the dirty group", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Page />, ["/start"]);

    await user.click(screen.getByLabelText("Edit Metadata providers"));
    await user.click(screen.getByRole("link", { name: "Leave" }));

    const prompt = await screen.findByRole("dialog", { name: "Discard unsaved changes?" });
    expect(prompt).toHaveTextContent("You have unsaved changes in: Metadata providers.");
    expect(location()).toBe("/start");
  });

  it("keeps the page when the user chooses Keep editing", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Page />, ["/start"]);

    await user.click(screen.getByLabelText("Edit Metadata providers"));
    await user.click(screen.getByRole("link", { name: "Leave" }));
    await user.click(await screen.findByRole("button", { name: "Keep editing" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(location()).toBe("/start");
    expect(screen.getByLabelText("Edit Metadata providers")).toBeChecked();
  });

  it("leaves the page when the user chooses Discard and leave", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Page />, ["/start"]);

    await user.click(screen.getByLabelText("Edit Metadata providers"));
    await user.click(screen.getByRole("link", { name: "Leave" }));
    await user.click(await screen.findByRole("button", { name: "Discard and leave" }));

    await waitFor(() => expect(location()).toBe("/elsewhere"));
  });

  it("follows the destination's own redirect after Discard and leave", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <Routes>
        <Route
          path="/form"
          element={
            <Page>
              <Link to="/old">Old settings</Link>
            </Page>
          }
        />
        <Route path="/old" element={<Navigate to="/new" replace />} />
        <Route
          path="/new"
          element={
            <>
              <p>New page</p>
              <Location />
            </>
          }
        />
      </Routes>,
      ["/form"],
    );

    await user.click(screen.getByLabelText("Edit Metadata providers"));
    await user.click(screen.getByRole("link", { name: "Old settings" }));
    await user.click(await screen.findByRole("button", { name: "Discard and leave" }));

    expect(await screen.findByText("New page")).toBeInTheDocument();
    expect(location()).toBe("/new");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("does not block a navigation while every source is clean", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Page />, ["/start"]);

    await user.click(screen.getByRole("link", { name: "Leave" }));

    await waitFor(() => expect(location()).toBe("/elsewhere"));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("lets hash and search changes through while dirty", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <Page>
        <Link to="#indexers">Jump to indexers</Link>
        <Link to="?tab=keys">Filter</Link>
      </Page>,
      ["/start"],
    );

    await user.click(screen.getByLabelText("Edit Metadata providers"));
    await user.click(screen.getByRole("link", { name: "Jump to indexers" }));
    await waitFor(() => expect(location()).toBe("/start#indexers"));
    await user.click(screen.getByRole("link", { name: "Filter" }));
    await waitFor(() => expect(location()).toBe("/start?tab=keys"));

    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("warns before unload only while a source is dirty", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Page />, ["/start"]);

    expect(unloadIsBlocked()).toBe(false);
    await user.click(screen.getByLabelText("Edit Metadata providers"));
    await waitFor(() => expect(unloadIsBlocked()).toBe(true));
    await user.click(screen.getByLabelText("Edit Metadata providers"));
    await waitFor(() => expect(unloadIsBlocked()).toBe(false));
  });

  it("discardAll clears the dirty state and detaches the unload warning", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <Page>
        <DirtyState />
      </Page>,
      ["/start"],
    );

    await user.click(screen.getByLabelText("Edit Metadata providers"));
    await waitFor(() => expect(screen.getByTestId("has-dirty")).toHaveTextContent("true"));
    expect(screen.getByTestId("metadata-dirty")).toHaveTextContent("true");
    await user.click(screen.getByRole("button", { name: "Discard all" }));

    await waitFor(() => expect(screen.getByTestId("has-dirty")).toHaveTextContent("false"));
    expect(screen.getByTestId("metadata-dirty")).toHaveTextContent("false");
    expect(unloadIsBlocked()).toBe(false);
  });

  it("counts a discarded source again once it goes clean and then dirty", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <Page>
        <DirtyState />
      </Page>,
      ["/start"],
    );
    const edit = screen.getByLabelText("Edit Metadata providers");

    await user.click(edit);
    await user.click(screen.getByRole("button", { name: "Discard all" }));
    await waitFor(() => expect(screen.getByTestId("has-dirty")).toHaveTextContent("false"));
    await user.click(edit);
    await user.click(edit);

    await waitFor(() => expect(screen.getByTestId("has-dirty")).toHaveTextContent("true"));
  });

  it("throws when a source registers outside the provider", () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);

    expect(() => render(<DirtySource />)).toThrow(
      "useDirtyRegistration must be used within UnsavedChangesProvider",
    );
  });

  it("throws when two sources register the same id", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    renderWithProviders(
      <Boundary>
        <DirtySource />
        <DirtySource label="Metadata again" />
      </Boundary>,
    );

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Duplicate unsaved-changes registration: plex.plex-server",
    );
  });

  it("survives a StrictMode double mount and still guards", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <StrictMode>
        <Page />
      </StrictMode>,
      ["/start"],
    );

    await user.click(screen.getByLabelText("Edit Metadata providers"));
    await user.click(screen.getByRole("link", { name: "Leave" }));

    expect(
      await screen.findByRole("dialog", { name: "Discard unsaved changes?" }),
    ).toBeInTheDocument();
  });
});

describe("forced navigation", () => {
  function SignOut() {
    const forcedNavigate = useForcedNavigate();
    return (
      <button
        type="button"
        onClick={() => forcedNavigate("/login", { replace: true, state: { from: "/start" } })}
      >
        Sign out
      </button>
    );
  }

  function Guard() {
    const [signedOut, setSignedOut] = useState(false);
    if (signedOut) {
      return <ForcedNavigate to="/login" replace state={{ from: "/start" }} />;
    }
    return (
      <button type="button" onClick={() => setSignedOut(true)}>
        Lose session
      </button>
    );
  }

  it("useForcedNavigate leaves a dirty page with no prompt and hands on its state", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <Page>
        <SignOut />
        <FromProbe />
      </Page>,
      ["/start"],
    );

    await user.click(screen.getByLabelText("Edit Metadata providers"));
    await user.click(screen.getByRole("button", { name: "Sign out" }));

    await waitFor(() => expect(location()).toBe("/login"));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByTestId("from")).toHaveTextContent("/start");
  });

  function GoHome() {
    const forcedNavigate = useForcedNavigate();
    return (
      <button type="button" onClick={() => forcedNavigate("/home")}>
        Go home
      </button>
    );
  }

  function Back() {
    const navigate = useNavigate();
    return (
      <button type="button" onClick={() => void navigate(-1)}>
        Back
      </button>
    );
  }

  it("ForcedNavigate redirects from a dirty page with no prompt and discards its sources", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <Page>
        <Guard />
        <DirtyState />
        <FromProbe />
      </Page>,
      ["/start"],
    );

    await user.click(screen.getByLabelText("Edit Metadata providers"));
    await user.click(screen.getByRole("button", { name: "Lose session" }));

    await waitFor(() => expect(location()).toBe("/login"));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByTestId("has-dirty")).toHaveTextContent("false");
    expect(screen.getByTestId("from")).toHaveTextContent("/start");
  });

  it("still guards a Back navigation onto an entry a forced navigation pushed", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <Page>
        <GoHome />
        <Back />
      </Page>,
      ["/start"],
    );

    await user.click(screen.getByRole("button", { name: "Go home" }));
    await waitFor(() => expect(location()).toBe("/home"));
    await user.click(screen.getByRole("link", { name: "Leave" }));
    await waitFor(() => expect(location()).toBe("/elsewhere"));
    await user.click(screen.getByLabelText("Edit Metadata providers"));
    await user.click(screen.getByRole("button", { name: "Back" }));

    expect(
      await screen.findByRole("dialog", { name: "Discard unsaved changes?" }),
    ).toBeInTheDocument();
    expect(location()).toBe("/elsewhere");
  });
});
