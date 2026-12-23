import { useState } from "react";
import { afterEach, describe, expect, expectTypeOf, it, vi } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClientProvider, useQuery, type QueryClient } from "@tanstack/react-query";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import { api } from "@/lib/api";
import type { ReconcileSettingsView, UserView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { apiError, makeUserView } from "@/test/fixtures";
import { server } from "@/test/server";
import { testQueryClient } from "@/test/render";
import { Switch } from "@/components/ui/switch";
import {
  useAutosaveSwitch,
  type AutosaveSwitchState,
  type ConfirmSpec,
} from "@/hooks/useAutosaveSwitch";

const LABEL = "Remove failed downloads";
const NOTE = "Applies without a restart.";
const TURN_ON = { title: "Remove failed downloads?", description: NOTE, confirmLabel: "Turn on" };
const TURN_OFF = {
  title: "Stop removing failed downloads?",
  description: NOTE,
  confirmLabel: "Turn off",
};

const ROW: ReconcileSettingsView = {
  orphan_sweep_interval_secs: 3600,
  orphan_tmp_min_age_secs: 86400,
  reconcile_enabled: true,
  reconcile_interval_secs: 60,
  removal_grace_secs: 600,
  remove_failed_from_client: false,
  soulseek_removal_grace_secs: 900,
  stall_ttl_secs: 3600,
  updated_at: 1,
};

type PutOutcome = "ok" | "fail";

interface ReconcileBackend {
  row: ReconcileSettingsView;
  log: string[];
  puts: Array<Record<string, unknown>>;
}

function serveReconcile(
  initial: Partial<ReconcileSettingsView> = {},
  onPut: (index: number) => PutOutcome | Promise<PutOutcome> = () => "ok",
): ReconcileBackend {
  const backend: ReconcileBackend = { row: { ...ROW, ...initial }, log: [], puts: [] };
  server.use(
    http.get("/api/reconcile-settings", () => {
      backend.log.push("GET");
      return HttpResponse.json(backend.row);
    }),
    http.put("/api/reconcile-settings", async ({ request }) => {
      const body = (await request.json()) as Record<string, unknown>;
      const index = backend.puts.length;
      backend.puts.push(body);
      backend.log.push(`PUT ${String(body.remove_failed_from_client)}`);
      if ((await onPut(index)) === "fail") {
        return apiError(500, "internal", "disk full");
      }
      backend.row = { ...backend.row, ...body };
      return HttpResponse.json(backend.row);
    }),
  );
  return backend;
}

function SwitchView({ state, label }: { state: AutosaveSwitchState; label: string }) {
  return (
    <>
      <Switch
        aria-label={label}
        checked={state.checked ?? false}
        disabled={state.disabled}
        onCheckedChange={state.onCheckedChange}
      />
      <p role="status">{state.statusText}</p>
      {state.confirmDialog}
    </>
  );
}

function gate(): { wait: Promise<void>; open: () => void } {
  let open: () => void = () => {};
  const wait = new Promise<void>((resolve) => {
    open = resolve;
  });
  return { wait, open };
}

function ReconcileSwitch({
  confirm,
}: {
  confirm?: { enable?: ConfirmSpec; disable?: ConfirmSpec } | undefined;
}) {
  useQuery({
    queryKey: queryKeys.reconcileSettings(),
    queryFn: ({ signal }) => api.getReconcileSettings(signal),
  });
  const state = useAutosaveSwitch<ReconcileSettingsView>({
    id: "remove-failed",
    label: LABEL,
    rowKey: queryKeys.reconcileSettings(),
    read: (row) => row.remove_failed_from_client,
    persist: {
      kind: "whole-row",
      fetchFresh: () => api.getReconcileSettings(),
      write: ({ updated_at: _updatedAt, ...fresh }, next) =>
        api.updateReconcileSettings({ ...fresh, remove_failed_from_client: next }),
    },
    ...(confirm ? { confirm } : {}),
  });
  return <SwitchView state={state} label={LABEL} />;
}

function renderWithClient(ui: React.ReactElement): QueryClient {
  const client = testQueryClient();
  render(
    <QueryClientProvider client={client}>
      {ui}
      <Toaster />
    </QueryClientProvider>,
  );
  return client;
}

async function loadedSwitch(expected: boolean): Promise<HTMLElement> {
  const toggle = await screen.findByRole("switch", { name: LABEL });
  await waitFor(() => expect(toggle).toBeEnabled());
  expect(toggle).toHaveAttribute("aria-checked", String(expected));
  return toggle;
}

describe("useAutosaveSwitch", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("shows the new value while the write is in flight, then Saved", async () => {
    const put = gate();
    const backend = serveReconcile({}, () => put.wait.then(() => "ok"));
    const user = userEvent.setup();
    renderWithClient(<ReconcileSwitch />);

    const toggle = await loadedSwitch(false);
    await user.click(toggle);

    expect(toggle).toHaveAttribute("aria-checked", "true");
    expect(screen.getByRole("status")).toHaveTextContent("Saving…");
    await waitFor(() => expect(backend.puts).toHaveLength(1));

    put.open();
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Saved"));
    expect(toggle).toHaveAttribute("aria-checked", "true");
    expect(backend.row.remove_failed_from_client).toBe(true);
  });

  it("whole-row: re-GETs the row through the API before the PUT and echoes its hidden fields", async () => {
    const backend = serveReconcile();
    const user = userEvent.setup();
    const client = renderWithClient(<ReconcileSwitch />);
    const fetchQuery = vi.spyOn(client, "fetchQuery");
    const ensureQueryData = vi.spyOn(client, "ensureQueryData");

    const toggle = await loadedSwitch(false);
    backend.row = { ...backend.row, stall_ttl_secs: 7200 };
    await user.click(toggle);

    await waitFor(() => expect(backend.puts).toHaveLength(1));
    expect(backend.log.slice(0, 3)).toEqual(["GET", "GET", "PUT true"]);
    expect(backend.puts[0]).toMatchObject({
      stall_ttl_secs: 7200,
      remove_failed_from_client: true,
    });
    expect(fetchQuery).not.toHaveBeenCalled();
    expect(ensureQueryData).not.toHaveBeenCalled();
  });

  it("partial: PATCHes without a GET first", async () => {
    let users: UserView[] = [makeUserView({ id: 2, username: "sam", role: "requester" })];
    const log: string[] = [];
    server.use(
      http.get("/api/users", () => {
        log.push("GET");
        return HttpResponse.json(users);
      }),
      http.patch("/api/users/2", async ({ request }) => {
        const body = (await request.json()) as { auto_approve: boolean };
        log.push(`PATCH ${String(body.auto_approve)}`);
        users = users.map((u) => (u.id === 2 ? { ...u, auto_approve: body.auto_approve } : u));
        return HttpResponse.json(users[0]);
      }),
    );
    function AutoApprove() {
      useQuery({ queryKey: queryKeys.users(), queryFn: ({ signal }) => api.listUsers(signal) });
      const state = useAutosaveSwitch<UserView[]>({
        id: "auto-approve-2",
        label: "Auto-approve",
        rowKey: queryKeys.users(),
        read: (rows) => rows.find((u) => u.id === 2)?.auto_approve ?? false,
        persist: { kind: "partial", write: (next) => api.updateUser(2, { auto_approve: next }) },
      });
      return <SwitchView state={state} label="Auto-approve" />;
    }
    const user = userEvent.setup();
    renderWithClient(<AutoApprove />);

    const toggle = await screen.findByRole("switch", { name: "Auto-approve" });
    await waitFor(() => expect(toggle).toBeEnabled());
    await user.click(toggle);

    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Saved"));
    expect(log.slice(0, 2)).toEqual(["GET", "PATCH true"]);
    expect(toggle).toHaveAttribute("aria-checked", "true");
  });

  it("serialises two rapid toggles: the second write starts after the first PUT answers", async () => {
    const first = gate();
    const backend = serveReconcile({}, (index) =>
      index === 0 ? first.wait.then(() => "ok") : "ok",
    );
    const user = userEvent.setup();
    renderWithClient(<ReconcileSwitch />);

    const toggle = await loadedSwitch(false);
    await user.click(toggle);
    await user.click(toggle);
    await waitFor(() => expect(backend.puts).toHaveLength(1));
    expect(backend.log).toEqual(["GET", "GET", "PUT true"]);

    first.open();
    await waitFor(() => expect(backend.puts).toHaveLength(2));
    expect(backend.log.slice(0, 5)).toEqual(["GET", "GET", "PUT true", "GET", "PUT false"]);
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Saved"));
    expect(toggle).toHaveAttribute("aria-checked", "false");
    expect(backend.row.remove_failed_from_client).toBe(false);
  });

  it("when the first of two rapid toggles fails, the display holds the second's value with no flicker", async () => {
    const first = gate();
    const backend = serveReconcile({}, (index) =>
      index === 0 ? first.wait.then(() => "fail") : "ok",
    );
    const user = userEvent.setup();
    renderWithClient(<ReconcileSwitch />);

    const toggle = await loadedSwitch(false);
    await user.click(toggle);
    await user.click(toggle);
    expect(toggle).toHaveAttribute("aria-checked", "false");
    // Another client turns it on meanwhile, so any refetch-and-show before the
    // latest write settles would flash "on".
    backend.row = { ...backend.row, remove_failed_from_client: true };

    const status = screen.getByRole("status");
    const seen: string[] = [];
    const observer = new MutationObserver(() => {
      seen.push(`${toggle.getAttribute("aria-checked") ?? ""}|${status.textContent ?? ""}`);
    });
    observer.observe(toggle, { attributes: true, attributeFilter: ["aria-checked"] });
    observer.observe(status, { childList: true, characterData: true, subtree: true });

    first.open();
    await waitFor(() => expect(backend.puts).toHaveLength(2));
    await waitFor(() => expect(status).toHaveTextContent("Saved"));
    observer.disconnect();

    expect(seen.filter((s) => s.startsWith("true|") || s.includes("Couldn't save"))).toEqual([]);
    expect(toggle).toHaveAttribute("aria-checked", "false");
    expect(backend.row.remove_failed_from_client).toBe(false);
  });

  it("a toggle made during the previous write's refetch keeps its value when that refetch lands", async () => {
    const refetch = gate();
    const second = gate();
    const backend = serveReconcile({}, (index) =>
      index === 1 ? second.wait.then(() => "ok") : "ok",
    );
    let gets = 0;
    server.use(
      http.get("/api/reconcile-settings", async () => {
        gets += 1;
        if (gets === 3) {
          await refetch.wait;
        }
        // Falls through to the reconcile handler, which answers with the row as it is then.
        return undefined;
      }),
    );
    const user = userEvent.setup();
    const client = renderWithClient(<ReconcileSwitch />);

    const toggle = await loadedSwitch(false);
    await user.click(toggle);
    await waitFor(() => expect(gets).toBe(3));
    await user.click(toggle);
    await waitFor(() => expect(backend.puts).toHaveLength(2));
    expect(toggle).toHaveAttribute("aria-checked", "false");

    const status = screen.getByRole("status");
    const seen: string[] = [];
    const observer = new MutationObserver(() => {
      seen.push(`${toggle.getAttribute("aria-checked") ?? ""}|${status.textContent ?? ""}`);
    });
    observer.observe(toggle, { attributes: true, attributeFilter: ["aria-checked"] });
    observer.observe(status, { childList: true, characterData: true, subtree: true });

    refetch.open();
    await waitFor(() =>
      expect(
        client.getQueryData<ReconcileSettingsView>(queryKeys.reconcileSettings())
          ?.remove_failed_from_client,
      ).toBe(true),
    );
    await waitFor(() =>
      expect(client.getQueryState(queryKeys.reconcileSettings())?.fetchStatus).toBe("idle"),
    );
    expect(toggle).toHaveAttribute("aria-checked", "false");
    expect(status).toHaveTextContent("Saving…");

    second.open();
    await waitFor(() => expect(status).toHaveTextContent("Saved"));
    observer.disconnect();

    expect(seen.filter((s) => s.startsWith("true|"))).toEqual([]);
    expect(toggle).toHaveAttribute("aria-checked", "false");
    expect(backend.row.remove_failed_from_client).toBe(false);
  });

  it("shows a failed save in its status, not in a toast, while the switch is on screen", async () => {
    serveReconcile({}, () => "fail");
    const user = userEvent.setup();
    renderWithClient(<ReconcileSwitch />);

    const toggle = await loadedSwitch(false);
    await user.click(toggle);

    await waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent("Couldn't save: disk full"),
    );
    expect(document.querySelector("[data-sonner-toast]")).toBeNull();
    expect(toggle).toHaveAttribute("aria-checked", "false");
  });

  it("toasts a failed Undo once its switch has left the screen, naming the setting and the cause", async () => {
    const backend = serveReconcile({}, (index) => (index === 0 ? "ok" : "fail"));
    const user = userEvent.setup();
    function Page() {
      const [shown, setShown] = useState(true);
      return (
        <>
          {shown ? <ReconcileSwitch /> : null}
          <button type="button" onClick={() => setShown(false)}>
            Leave settings
          </button>
        </>
      );
    }
    renderWithClient(<Page />);

    await user.click(await loadedSwitch(false));
    const undo = await screen.findByRole("button", { name: "Undo" });
    await user.click(screen.getByRole("button", { name: "Leave settings" }));
    await user.click(undo);

    await waitFor(() => expect(backend.puts).toHaveLength(2));
    expect(backend.row.remove_failed_from_client).toBe(true);
    expect(await screen.findByText(`${LABEL}: couldn't save`)).toBeInTheDocument();
    expect(screen.getByText("disk full")).toBeInTheDocument();
  });

  it("when the second of two rapid toggles fails, the display returns to the first's value after the refetch", async () => {
    const first = gate();
    const backend = serveReconcile({}, (index) =>
      index === 0 ? first.wait.then(() => "ok") : "fail",
    );
    const user = userEvent.setup();
    renderWithClient(<ReconcileSwitch />);

    const toggle = await loadedSwitch(false);
    await user.click(toggle);
    await user.click(toggle);
    first.open();

    await waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent("Couldn't save: disk full"),
    );
    expect(toggle).toHaveAttribute("aria-checked", "true");
    expect(backend.row.remove_failed_from_client).toBe(true);
    expect(backend.log.at(-1)).toBe("GET");
  });

  it("a saved write whose refetch fails keeps showing the saved value until the row loads again", async () => {
    const backend = serveReconcile();
    let gets = 0;
    server.use(
      http.get("/api/reconcile-settings", () => {
        gets += 1;
        return gets === 3 ? apiError(503, "internal", "unavailable") : undefined;
      }),
    );
    const user = userEvent.setup();
    const client = renderWithClient(<ReconcileSwitch />);

    const toggle = await loadedSwitch(false);
    await user.click(toggle);

    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Saved"));
    expect(client.getQueryState(queryKeys.reconcileSettings())?.status).toBe("error");
    expect(backend.row.remove_failed_from_client).toBe(true);
    expect(toggle).toHaveAttribute("aria-checked", "true");

    backend.row = { ...backend.row, remove_failed_from_client: false };
    await act(() => client.refetchQueries({ queryKey: queryKeys.reconcileSettings() }));
    expect(toggle).toHaveAttribute("aria-checked", "false");
  });

  it("Undo writes the previous value and raises no second undo toast", async () => {
    const backend = serveReconcile();
    const user = userEvent.setup();
    renderWithClient(<ReconcileSwitch />);

    const toggle = await loadedSwitch(false);
    await user.click(toggle);
    expect(await screen.findByText(`${LABEL}: on`)).toBeInTheDocument();

    await user.click(await screen.findByRole("button", { name: "Undo" }));
    await waitFor(() => expect(backend.puts).toHaveLength(2));
    expect(backend.puts[1]).toMatchObject({ remove_failed_from_client: false });
    await waitFor(() => expect(toggle).toHaveAttribute("aria-checked", "false"));
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Saved"));
    expect(screen.queryByText(`${LABEL}: off`)).not.toBeInTheDocument();
  });

  it("confirms before enabling and writes only after the confirm", async () => {
    const backend = serveReconcile();
    const user = userEvent.setup();
    renderWithClient(<ReconcileSwitch confirm={{ enable: TURN_ON }} />);

    const toggle = await loadedSwitch(false);
    await user.click(toggle);
    expect(
      await screen.findByRole("dialog", { name: "Remove failed downloads?" }),
    ).toBeInTheDocument();
    expect(toggle).toHaveAttribute("aria-checked", "false");
    expect(backend.puts).toHaveLength(0);

    await user.click(screen.getByRole("button", { name: "Turn on" }));
    await waitFor(() => expect(backend.puts).toHaveLength(1));
    expect(backend.puts[0]).toMatchObject({ remove_failed_from_client: true });
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Saved"));
  });

  it("confirms before disabling", async () => {
    const backend = serveReconcile({ remove_failed_from_client: true });
    const user = userEvent.setup();
    renderWithClient(<ReconcileSwitch confirm={{ disable: TURN_OFF }} />);

    const toggle = await loadedSwitch(true);
    await user.click(toggle);
    await user.click(await screen.findByRole("button", { name: "Turn off" }));

    await waitFor(() => expect(backend.puts).toHaveLength(1));
    expect(backend.puts[0]).toMatchObject({ remove_failed_from_client: false });
  });

  it("cancelling the confirm leaves the switch unchanged and writes nothing", async () => {
    const backend = serveReconcile();
    const user = userEvent.setup();
    renderWithClient(<ReconcileSwitch confirm={{ enable: TURN_ON }} />);

    const toggle = await loadedSwitch(false);
    await user.click(toggle);
    await user.click(await screen.findByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(toggle).toHaveAttribute("aria-checked", "false");
    expect(screen.getByRole("status")).toBeEmptyDOMElement();
    expect(backend.log).toEqual(["GET"]);
  });

  it("an async confirm spec resolves before the dialog enables its confirm button", async () => {
    const spec = gate();
    const backend = serveReconcile({ remove_failed_from_client: true });
    const user = userEvent.setup();
    renderWithClient(
      <ReconcileSwitch
        confirm={{
          disable: () =>
            spec.wait.then(() => ({
              title: "Block 2 connections?",
              description: NOTE,
              confirmLabel: "Block",
            })),
        }}
      />,
    );

    const toggle = await loadedSwitch(true);
    await user.click(toggle);
    expect(await screen.findByText("Checking what this change affects…")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Confirm" })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Block" })).not.toBeInTheDocument();

    spec.open();
    const block = await screen.findByRole("button", { name: "Block" });
    expect(block).toBeEnabled();
    expect(screen.getByRole("dialog", { name: "Block 2 connections?" })).toBeInTheDocument();
    await user.click(block);

    await waitFor(() => expect(backend.puts).toHaveLength(1));
    expect(backend.puts[0]).toMatchObject({ remove_failed_from_client: false });
  });

  it("an async confirm spec that fails writes nothing and says why in the status", async () => {
    const backend = serveReconcile({ remove_failed_from_client: true });
    const user = userEvent.setup();
    renderWithClient(
      <ReconcileSwitch confirm={{ disable: () => Promise.reject(new Error("lookup failed")) }} />,
    );

    const toggle = await loadedSwitch(true);
    await user.click(toggle);

    await waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent(
        "Nothing changed, the confirmation couldn't be prepared: lookup failed",
      ),
    );
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(toggle).toHaveAttribute("aria-checked", "true");
    expect(backend.log).toEqual(["GET"]);
  });

  it("cancelling while an async confirm spec resolves writes nothing", async () => {
    const spec = gate();
    const backend = serveReconcile({ remove_failed_from_client: true });
    const user = userEvent.setup();
    renderWithClient(
      <ReconcileSwitch
        confirm={{
          disable: () =>
            spec.wait.then(() => ({ title: "Block?", description: NOTE, confirmLabel: "Block" })),
        }}
      />,
    );

    const toggle = await loadedSwitch(true);
    await user.click(toggle);
    await user.click(await screen.findByRole("button", { name: "Cancel" }));
    spec.open();

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(screen.queryByRole("button", { name: "Block" })).not.toBeInTheDocument();
    expect(toggle).toHaveAttribute("aria-checked", "true");
    expect(backend.log).toEqual(["GET"]);
  });

  it("Undo into a confirmed direction confirms again", async () => {
    const backend = serveReconcile();
    const user = userEvent.setup();
    renderWithClient(<ReconcileSwitch confirm={{ disable: TURN_OFF }} />);

    const toggle = await loadedSwitch(false);
    await user.click(toggle);
    await waitFor(() => expect(backend.puts).toHaveLength(1));
    await user.click(await screen.findByRole("button", { name: "Undo" }));

    expect(
      await screen.findByRole("dialog", { name: "Stop removing failed downloads?" }),
    ).toBeInTheDocument();
    expect(backend.puts).toHaveLength(1);
    await user.click(screen.getByRole("button", { name: "Turn off" }));
    await waitFor(() => expect(backend.puts).toHaveLength(2));
    expect(backend.puts[1]).toMatchObject({ remove_failed_from_client: false });
  });

  it("an Undo into a confirmed direction after its switch left the screen writes nothing and says so", async () => {
    const backend = serveReconcile();
    const user = userEvent.setup();
    function Page() {
      const [shown, setShown] = useState(true);
      return (
        <>
          {shown ? <ReconcileSwitch confirm={{ disable: TURN_OFF }} /> : null}
          <button type="button" onClick={() => setShown(false)}>
            Leave settings
          </button>
        </>
      );
    }
    renderWithClient(<Page />);

    await user.click(await loadedSwitch(false));
    const undo = await screen.findByRole("button", { name: "Undo" });
    await user.click(screen.getByRole("button", { name: "Leave settings" }));
    await user.click(undo);

    expect(
      await screen.findByText(`${LABEL}: not undone, open the setting to change it back`),
    ).toBeInTheDocument();
    expect(backend.puts).toHaveLength(1);
    expect(backend.row.remove_failed_from_client).toBe(true);
  });

  it("does not take a confirm with checkboxes, since nothing would read their answers", () => {
    expectTypeOf(TURN_ON).toExtend<ConfirmSpec>();
    const checkbox = { label: "Also clear history", checked: false };
    expectTypeOf({ ...TURN_ON, checkbox }).not.toExtend<ConfirmSpec>();
    expectTypeOf({
      ...TURN_ON,
      extraCheckbox: { label: "Also clear history", detail: "For good" },
    }).not.toExtend<ConfirmSpec>();
  });

  it("does not take a confirm's own write or focus target: the switch queues the write and keeps focus", () => {
    expectTypeOf({ ...TURN_ON, action: () => Promise.resolve() }).not.toExtend<ConfirmSpec>();
    expectTypeOf({ ...TURN_ON, returnFocus: () => null }).not.toExtend<ConfirmSpec>();
  });
});
