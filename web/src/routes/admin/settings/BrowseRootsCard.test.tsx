import { afterEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Link, Route, Routes } from "react-router";

import type { BrowseSettingsView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { server } from "@/test/server";
import { stubDesktop } from "@/test/music";
import { renderWithProviders, testQueryClient } from "@/test/render";
import { BrowseRootsCard, BrowseRootsPage } from "@/routes/admin/settings/BrowseRootsCard";
import { apiError } from "@/test/fixtures";

const SETTINGS: BrowseSettingsView = {
  roots: ["/srv/media"],
  updated_at: 1700000000,
};

function stubGet(settings: BrowseSettingsView = SETTINGS) {
  server.use(http.get("/api/browse-settings", () => HttpResponse.json(settings)));
}

const PAGE = "/admin/settings/library/browse-roots";

function BrowseRootsCardForm() {
  return (
    <Routes>
      <Route path={PAGE} element={<BrowseRootsPage />} />
    </Routes>
  );
}

function renderForm(extra: React.ReactNode = null) {
  return renderWithProviders(
    <>
      <BrowseRootsCardForm />
      {extra}
    </>,
    [PAGE],
  );
}

describe("BrowseRootsPage", () => {
  it("adds a root and saves the FULL list", async () => {
    stubGet();
    let body: Record<string, unknown> | null = null;
    server.use(
      http.put("/api/browse-settings", async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json(SETTINGS);
      }),
    );
    const user = userEvent.setup();
    renderForm();

    await waitFor(() => expect(screen.getByLabelText("Browse root 1")).toHaveValue("/srv/media"));
    await user.click(screen.getByRole("button", { name: "Add root" }));
    await user.type(screen.getByLabelText("Browse root 2"), "/srv/extra");
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(body).not.toBeNull());
    expect(body).toEqual({ roots: ["/srv/media", "/srv/extra"] });
  });

  it("blocks a relative path inline", async () => {
    stubGet();
    let put = false;
    server.use(
      http.put("/api/browse-settings", () => {
        put = true;
        return HttpResponse.json(SETTINGS);
      }),
    );
    const user = userEvent.setup();
    renderForm();

    const input = await screen.findByLabelText("Browse root 1");
    await waitFor(() => expect(input).toHaveValue("/srv/media"));
    await user.clear(input);
    await user.type(input, "relative/path");
    await user.click(screen.getByRole("button", { name: "Save" }));

    expect(await screen.findByText("Path must be absolute (start with /)")).toBeInTheDocument();
    expect(put).toBe(false);
  });

  it("says one thing under each path it refuses, and saves them trimmed once they stand", async () => {
    stubGet({ ...SETTINGS, roots: ["/srv/media", "/srv/../etc", "../etc"] });
    let body: unknown = null;
    server.use(
      http.put("/api/browse-settings", async ({ request }) => {
        body = await request.json();
        return HttpResponse.json(SETTINGS);
      }),
    );
    const user = userEvent.setup();
    renderForm();

    await user.click(await screen.findByRole("button", { name: "Add root" }));
    await user.click(screen.getByRole("button", { name: "Save" }));

    expect(await screen.findByText("Path is required")).toBeInTheDocument();
    expect(screen.getAllByText(/^Path /).map((said) => said.textContent)).toEqual([
      "Path must not contain ..",
      "Path must be absolute (start with /)",
      "Path is required",
    ]);
    expect(body).toBeNull();

    await user.type(screen.getByLabelText("Browse root 4"), " /srv/tv ");
    await user.click(screen.getByRole("button", { name: "Remove browse root 3" }));
    await user.click(screen.getByRole("button", { name: "Remove browse root 2" }));
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(body).toEqual({ roots: ["/srv/media", "/srv/tv"] }));
  });

  it("surfaces a server 400 in the card, not a silent failure", async () => {
    stubGet();
    server.use(
      http.put("/api/browse-settings", () => apiError(400, "invalid", "Root outside allowed tree")),
    );
    const user = userEvent.setup();
    renderForm();

    await waitFor(() => expect(screen.getByLabelText("Browse root 1")).toHaveValue("/srv/media"));
    await user.click(screen.getByRole("button", { name: "Add root" }));
    await user.type(screen.getByLabelText("Browse root 2"), "/srv");
    await user.click(screen.getByRole("button", { name: "Save" }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Root outside allowed tree");
    expect(alert.closest('[data-slot="save-bar"]')).not.toBeNull();
  });

  it("shows the save bar only once a root changes", async () => {
    stubGet();
    const user = userEvent.setup();
    renderForm();

    await waitFor(() => expect(screen.getByLabelText("Browse root 1")).toHaveValue("/srv/media"));
    expect(screen.queryByText("Unsaved changes")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Save" })).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Remove browse root 1" }));
    expect(screen.getByText("Unsaved changes")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();
  });

  it("says Saving while the save runs, with Save and Discard held", async () => {
    stubGet();
    let answer: () => void = () => undefined;
    server.use(
      http.put(
        "/api/browse-settings",
        () =>
          new Promise<Response>((resolve) => {
            answer = () => resolve(HttpResponse.json({ ...SETTINGS, roots: [] }));
          }),
      ),
    );
    const user = userEvent.setup();
    renderForm();

    await waitFor(() => expect(screen.getByLabelText("Browse root 1")).toHaveValue("/srv/media"));
    await user.click(screen.getByRole("button", { name: "Remove browse root 1" }));
    await user.click(screen.getByRole("button", { name: "Save" }));

    expect(await screen.findByText("Saving…")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Discard" })).toBeDisabled();
    answer();
    await waitFor(() => expect(screen.queryByText("Saving…")).not.toBeInTheDocument());
  });

  it("puts the saved roots back on Discard and hides the save bar", async () => {
    stubGet();
    const user = userEvent.setup();
    renderForm();

    await waitFor(() => expect(screen.getByLabelText("Browse root 1")).toHaveValue("/srv/media"));
    await user.click(screen.getByRole("button", { name: "Remove browse root 1" }));
    await user.click(screen.getByRole("button", { name: "Discard" }));

    expect(screen.getByLabelText("Browse root 1")).toHaveValue("/srv/media");
    expect(screen.queryByText("Unsaved changes")).not.toBeInTheDocument();
  });

  it("asks before navigating away from unsaved changes", async () => {
    stubGet();
    const user = userEvent.setup();
    renderForm(<Link to="/elsewhere">Leave</Link>);

    await waitFor(() => expect(screen.getByLabelText("Browse root 1")).toHaveValue("/srv/media"));
    await user.type(screen.getByLabelText("Browse root 1"), "/movies");
    await user.click(screen.getByRole("link", { name: "Leave" }));

    const prompt = await screen.findByRole("dialog", { name: "Discard unsaved changes?" });
    expect(within(prompt).getByText(/Browse roots/)).toBeInTheDocument();
  });

  it("renders no form until the GET lands", async () => {
    let resolveGet: () => void = () => {};
    const gate = new Promise<void>((resolve) => {
      resolveGet = resolve;
    });
    server.use(
      http.get("/api/browse-settings", async () => {
        await gate;
        return HttpResponse.json(SETTINGS);
      }),
    );
    renderForm();

    expect(
      await screen.findByRole("heading", { level: 1, name: "Browse roots" }),
    ).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Save" })).not.toBeInTheDocument();

    resolveGet();
    await waitFor(() => expect(screen.getByLabelText("Browse root 1")).toHaveValue("/srv/media"));
  });
});

describe("BrowseRootsCard", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("is a row in Advanced naming the folders, Edit opening the form in place from lg", async () => {
    stubDesktop();
    server.use(
      http.get("/api/browse-settings", () =>
        HttpResponse.json({ roots: ["/library/tv", "/music"], updated_at: null }),
      ),
    );
    const user = userEvent.setup();
    renderWithProviders(<BrowseRootsCard />, ["/admin/settings/library"]);

    expect(screen.getByRole("region", { name: "Advanced" })).toHaveAttribute("id", "browse-roots");
    const edit = await screen.findByRole("button", { name: "Edit Browse roots" });
    expect(edit).toHaveAttribute("aria-expanded", "false");
    await waitFor(() =>
      expect(screen.getByText("/music").parentElement).toHaveTextContent(
        "Folder picker opens /library/tv, /music",
      ),
    );
    expect(screen.queryByRole("textbox", { name: "Browse root 1" })).toBeNull();

    await user.click(edit);

    expect(await screen.findByRole("textbox", { name: "Browse root 1" })).toHaveValue(
      "/library/tv",
    );
  });

  it("asks before Close drops unsaved roots, and keeps them on Keep editing", async () => {
    stubDesktop();
    stubGet();
    const user = userEvent.setup();
    renderWithProviders(<BrowseRootsCard />, ["/admin/settings/library#browse-roots"]);

    await waitFor(() => expect(screen.getByLabelText("Browse root 1")).toHaveValue("/srv/media"));
    await user.click(screen.getByRole("button", { name: "Add root" }));
    await user.type(screen.getByLabelText("Browse root 2"), "/srv/extra");
    expect(screen.getByText("Unsaved changes")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Close Browse roots" }));
    await user.click(await screen.findByRole("button", { name: "Keep editing" }));

    expect(screen.getByLabelText("Browse root 2")).toHaveValue("/srv/extra");
  });

  it("still asks before leaving while the pane holds unsaved roots", async () => {
    stubDesktop();
    stubGet();
    const user = userEvent.setup();
    renderWithProviders(
      <>
        <BrowseRootsCard />
        <Link to="/elsewhere">Leave</Link>
      </>,
      ["/admin/settings/library#browse-roots"],
    );

    await waitFor(() => expect(screen.getByLabelText("Browse root 1")).toHaveValue("/srv/media"));
    await user.click(screen.getByRole("button", { name: "Add root" }));
    await user.click(screen.getByRole("link", { name: "Leave" }));

    expect(
      await screen.findByRole("dialog", { name: "Discard unsaved changes?" }),
    ).toBeInTheDocument();
  });

  it("opens in place when the page loads on its anchor", async () => {
    stubDesktop();
    stubGet();
    renderWithProviders(<BrowseRootsCard />, ["/admin/settings/library#browse-roots"]);

    expect(await screen.findByRole("button", { name: "Close Browse roots" })).toHaveAttribute(
      "aria-expanded",
      "true",
    );
    await waitFor(() => expect(screen.getByLabelText("Browse root 1")).toHaveValue("/srv/media"));
  });

  it("says that with none saved the picker opens every folder cider sees", async () => {
    stubDesktop();
    stubGet({ roots: [], updated_at: null });
    const user = userEvent.setup();
    renderWithProviders(<BrowseRootsCard />, ["/admin/settings/library"]);

    expect(
      await screen.findByText("Folder picker opens the folders cider sees"),
    ).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Edit Browse roots" }));

    expect(
      await screen.findByText("No browse roots. Add one to narrow the folder picker."),
    ).toBeInTheDocument();
  });

  it("says so below lg too", async () => {
    stubGet({ roots: [], updated_at: null });
    renderWithProviders(<BrowseRootsCard />, ["/admin/settings/library"]);

    await waitFor(() =>
      expect(screen.getByRole("link", { name: /Browse roots/ })).toHaveTextContent(
        "Browse roots All folders cider sees",
      ),
    );
  });

  it("asks for the picker's folders again once a save changed them", async () => {
    stubGet();
    server.use(http.put("/api/browse-settings", () => HttpResponse.json(SETTINGS)));
    const user = userEvent.setup();
    const queryClient = testQueryClient();
    queryClient.setQueryData(queryKeys.browse(""), []);
    renderWithProviders(<BrowseRootsCardForm />, [PAGE], { queryClient });

    await user.click(await screen.findByRole("button", { name: "Remove browse root 1" }));
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() =>
      expect(queryClient.getQueryState(queryKeys.browse(""))?.isInvalidated).toBe(true),
    );
  });

  it("pushes its page below lg, counting the folders", async () => {
    stubGet();
    renderWithProviders(<BrowseRootsCard />, ["/admin/settings/library"]);

    const link = await screen.findByRole("link", { name: /Browse roots/ });
    expect(link).toHaveAttribute("href", PAGE);
    await waitFor(() => expect(link).toHaveTextContent("Browse roots 1 folder"));
  });
});
