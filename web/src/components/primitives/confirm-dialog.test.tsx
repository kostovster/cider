import { describe, expect, it, vi } from "vitest";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { ShieldX, type LucideIcon } from "lucide-react";

import {
  ConfirmCancelledError,
  useConfirmDialog,
  type ConfirmRequest,
  type DeleteConfirm,
  type PlainConfirm,
  type UseConfirmDialog,
} from "@/components/primitives/confirm-dialog";
import { ApiError } from "@/lib/api";
import { holdClosing } from "@/test/closing";
import { AT_REST_AND_HOVERED, classesOf, expectText } from "@/test/contrast";

function Harness({ onResult, icon }: { onResult: (result: unknown) => void; icon?: LucideIcon }) {
  const { confirm, dialog } = useConfirmDialog();
  return (
    <>
      <button
        type="button"
        onClick={() => {
          confirm({
            title: "Delete 3 movies?",
            description: "This cannot be undone.",
            ...(icon ? { icon } : {}),
          }).then(
            () => onResult({ ok: true }),
            (error: unknown) => onResult({ ok: false, error: String(error) }),
          );
        }}
      >
        open
      </button>
      {dialog}
    </>
  );
}

function RequestHarness({
  request,
  onResult,
}: {
  request: () => ConfirmRequest;
  onResult: (result: unknown) => void;
}) {
  const { confirm, dialog } = useConfirmDialog();
  return (
    <>
      <button
        type="button"
        onClick={() => {
          confirm(request()).then(
            () => onResult({ ok: true }),
            (error: unknown) => onResult({ ok: false, error }),
          );
        }}
      >
        open
      </button>
      {dialog}
    </>
  );
}

function ExposedHarness({ expose }: { expose: (confirm: UseConfirmDialog["confirm"]) => void }) {
  const { confirm, dialog } = useConfirmDialog();
  expose(confirm);
  return dialog;
}

function gate<T = void>(): {
  wait: Promise<T>;
  open: (value: T) => void;
  fail: (error: Error) => void;
} {
  let open: (value: T) => void = () => {};
  let fail: (error: Error) => void = () => {};
  const wait = new Promise<T>((resolve, reject) => {
    open = resolve;
    fail = reject;
  });
  return { wait, open, fail };
}

const DELETE_TITLE: DeleteConfirm = {
  deleteShape: "title",
  title: "Delete Heat?",
  confirmLabel: "Delete movie",
  checkbox: { label: "Also delete files", checked: false },
  action: () => Promise.resolve(),
};

const DELETE_FILE: DeleteConfirm = {
  deleteShape: "file",
  title: "Delete this file?",
  confirmLabel: "Delete file",
  checkbox: { label: "Delete from disk", checked: false },
  extraCheckbox: { label: "Blocklist this release", detail: "It won’t be grabbed again" },
  action: () => Promise.resolve(),
};

describe("useConfirmDialog", () => {
  it("takes no option of the other dialog", () => {
    const ask = (request: ConfirmRequest) => request;
    // @ts-expect-error A plain confirm has no checkbox.
    ask({ title: "Stop?", checkbox: { label: "Also stop the rest", checked: false } });
    // @ts-expect-error Nor one that takes the others over.
    ask({ title: "Stop?", takeover: { label: "All", detail: "Now", confirmLabel: "All" } });
    const { title, checkbox, action } = DELETE_TITLE;
    // @ts-expect-error A delete has no badge.
    ask({ deleteShape: "title", title, checkbox, action, icon: ShieldX });
    // @ts-expect-error Nor the drawn layout of a plain confirm.
    ask({ deleteShape: "title", title, checkbox, action, drawn: true });
    const look = { tone: "primary", drawn: true, cancelLabel: "Keep" } as const;
    // @ts-expect-error A delete's options, spread into a plain confirm.
    ask({ title: "Stop?", ...{ checkbox } });
    // @ts-expect-error A plain confirm's options, spread into a delete.
    ask({ ...DELETE_TITLE, ...look });
    // @ts-expect-error Its second choice always says what it does.
    ask({ ...DELETE_FILE, extraCheckbox: { label: "Blocklist this release" } });
  });

  it("hands the action the checkbox state on confirm, then resolves", async () => {
    const onResult = vi.fn();
    const action = vi.fn(() => Promise.resolve());
    render(<RequestHarness onResult={onResult} request={() => ({ ...DELETE_TITLE, action })} />);

    await userEvent.click(screen.getByRole("button", { name: "open" }));
    expect(screen.getByText("Delete Heat?")).toBeInTheDocument();

    await userEvent.click(screen.getByRole("checkbox", { name: "Also delete files" }));
    await userEvent.click(screen.getByRole("button", { name: "Delete movie" }));

    await waitFor(() => expect(onResult).toHaveBeenCalledWith({ ok: true }));
    expect(action).toHaveBeenCalledWith({
      checkbox: true,
      extraCheckbox: false,
      takeover: false,
    });
  });

  it("hands the action both checkbox states independently", async () => {
    const action = vi.fn(() => Promise.resolve());
    render(<RequestHarness onResult={vi.fn()} request={() => ({ ...DELETE_FILE, action })} />);

    await userEvent.click(screen.getByRole("button", { name: "open" }));
    await userEvent.click(screen.getByRole("checkbox", { name: "Blocklist this release" }));
    await userEvent.click(screen.getByRole("button", { name: "Delete file" }));

    await waitFor(() =>
      expect(action).toHaveBeenCalledWith({
        checkbox: false,
        extraCheckbox: true,
        takeover: false,
      }),
    );
  });

  it("starts a delete that replaces another with ticks of its own", async () => {
    const user = userEvent.setup();
    let confirm: UseConfirmDialog["confirm"] | null = null;
    render(
      <ExposedHarness
        expose={(next) => {
          confirm = next;
        }}
      />,
    );
    const open = (request: ConfirmRequest) =>
      act(() => {
        void confirm?.(request).catch(() => undefined);
      });

    open(DELETE_TITLE);
    await user.click(screen.getByRole("checkbox", { name: "Also delete files" }));
    open({ ...DELETE_TITLE, title: "Delete Ronin?" });

    expect(screen.getByRole("dialog", { name: "Delete Ronin?" })).toBeInTheDocument();
    expect(screen.getByRole("checkbox", { name: "Also delete files" })).not.toBeChecked();
  });

  describe("a checkbox that takes the two others over", () => {
    const takeover = {
      ...DELETE_FILE,
      takeover: { label: "Get another copy", detail: "Searches now", confirmLabel: "Get it" },
    };
    const boxes = () =>
      ["Get another copy", "Delete from disk", "Blocklist this release"].map((name) => {
        const box = screen.getByRole("checkbox", { name });
        return [box.getAttribute("aria-checked"), box.hasAttribute("disabled")];
      });

    it("ticks and locks both, names the button and answers all three", async () => {
      const user = userEvent.setup();
      const action = vi.fn(() => Promise.resolve());
      render(<RequestHarness onResult={vi.fn()} request={() => ({ ...takeover, action })} />);
      await user.click(screen.getByRole("button", { name: "open" }));
      expect(boxes()).toEqual([
        ["false", false],
        ["false", false],
        ["false", false],
      ]);

      await user.click(screen.getByRole("checkbox", { name: "Get another copy" }));

      expect(boxes()).toEqual([
        ["true", false],
        ["true", true],
        ["true", true],
      ]);
      expect(screen.queryByRole("button", { name: "Delete file" })).toBeNull();
      await user.click(screen.getByRole("button", { name: "Get it" }));
      await waitFor(() =>
        expect(action).toHaveBeenCalledWith({
          checkbox: true,
          extraCheckbox: true,
          takeover: true,
        }),
      );
    });

    it("gives both back what they held once unticked", async () => {
      const user = userEvent.setup();
      const action = vi.fn(() => Promise.resolve());
      render(<RequestHarness onResult={vi.fn()} request={() => ({ ...takeover, action })} />);
      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(screen.getByRole("checkbox", { name: "Blocklist this release" }));
      await user.click(screen.getByRole("checkbox", { name: "Get another copy" }));
      await user.click(screen.getByRole("checkbox", { name: "Get another copy" }));

      expect(boxes()).toEqual([
        ["false", false],
        ["false", false],
        ["true", false],
      ]);
      await user.click(screen.getByRole("button", { name: "Delete file" }));
      await waitFor(() =>
        expect(action).toHaveBeenCalledWith({
          checkbox: false,
          extraCheckbox: true,
          takeover: false,
        }),
      );
    });

    it("opens unticked again after a confirm that had it ticked", async () => {
      const user = userEvent.setup();
      render(<RequestHarness onResult={vi.fn()} request={() => takeover} />);
      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(screen.getByRole("checkbox", { name: "Get another copy" }));
      await user.click(screen.getByRole("button", { name: "Get it" }));
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

      await user.click(screen.getByRole("button", { name: "open" }));

      expect(screen.getByRole("checkbox", { name: "Get another copy" })).not.toBeChecked();
      expect(screen.getByRole("button", { name: "Delete file" })).toBeInTheDocument();
    });
  });

  it("renders no second checkbox when none is asked for", async () => {
    render(<RequestHarness onResult={vi.fn()} request={() => DELETE_TITLE} />);

    await userEvent.click(screen.getByRole("button", { name: "open" }));
    expect(screen.getAllByRole("checkbox")).toHaveLength(1);
  });

  it("rejects on cancel", async () => {
    const onResult = vi.fn();
    render(<Harness onResult={onResult} />);

    await userEvent.click(screen.getByRole("button", { name: "open" }));
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));

    await waitFor(() =>
      expect(onResult).toHaveBeenCalledWith({
        ok: false,
        error: "Error: cancelled",
      }),
    );
  });

  it("renders the confirm button as a solid destructive CTA", async () => {
    render(<Harness onResult={() => {}} />);
    await userEvent.click(screen.getByRole("button", { name: "open" }));
    const confirm = screen.getByRole("button", { name: "Confirm" });
    expect(confirm).toHaveClass("bg-destructive", "text-background");
    expect(confirm).not.toHaveClass("bg-status-failed-soft");
    expect(confirm).toHaveAttribute("data-variant", "default");
  });

  it("renders the primary blue confirm button for what gets something, also while loading", async () => {
    const user = userEvent.setup();
    const load = gate<PlainConfirm>();
    render(
      <RequestHarness
        onResult={vi.fn()}
        request={() => ({ title: "Get all?", tone: "primary", load: () => load.wait })}
      />,
    );

    await user.click(screen.getByRole("button", { name: "open" }));
    const loading = screen.getByRole("button", { name: "Confirm" });
    expect(loading).toHaveClass("bg-primary", "text-primary-foreground");
    expect(loading).not.toHaveClass("bg-destructive");
    load.open({ title: "Get 64?", tone: "primary", confirmLabel: "Get 64" });

    const confirm = await screen.findByRole("button", { name: "Get 64" });
    expect(confirm).toHaveClass("bg-primary", "text-primary-foreground", "font-semibold");
    expect(confirm).not.toHaveClass("bg-destructive");
  });

  it("renders the cancel button as an outline", async () => {
    render(<Harness onResult={() => {}} />);
    await userEvent.click(screen.getByRole("button", { name: "open" }));
    expect(screen.getByRole("button", { name: "Cancel" })).toHaveAttribute(
      "data-variant",
      "outline",
    );
  });

  it("renders the danger template — badge + wider surface — when an icon is given", async () => {
    render(<Harness onResult={() => {}} icon={ShieldX} />);
    await userEvent.click(screen.getByRole("button", { name: "open" }));
    const surface = screen.getByRole("dialog");
    expect(surface).toHaveClass("sm:max-w-[430px]");
    expect(surface.querySelector(".lucide-shield-x")).not.toBeNull();
  });

  it("keeps the compact surface with no badge when no icon is given", async () => {
    render(<Harness onResult={() => {}} />);
    await userEvent.click(screen.getByRole("button", { name: "open" }));
    const surface = screen.getByRole("dialog");
    expect(surface).toHaveClass("sm:max-w-[340px]");
    expect(surface.querySelector(".lucide-shield-x")).toBeNull();
  });

  describe("with an action", () => {
    it("runs the action with the dialog open and the confirm pending, then resolves", async () => {
      const user = userEvent.setup();
      const onResult = vi.fn();
      const write = gate();
      render(
        <RequestHarness
          onResult={onResult}
          request={() => ({
            title: "Delete qbit?",
            description: "Gone for good.",
            confirmLabel: "Delete",
            action: () => write.wait,
          })}
        />,
      );

      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(screen.getByRole("button", { name: "Delete" }));

      expect(screen.getByRole("dialog", { name: "Delete qbit?" })).toHaveAttribute(
        "aria-busy",
        "true",
      );
      expect(screen.getByRole("button", { name: "Delete" })).toHaveAttribute(
        "aria-disabled",
        "true",
      );
      expect(screen.getByRole("button", { name: "Cancel" })).toBeDisabled();
      expect(onResult).not.toHaveBeenCalled();

      write.open();
      await waitFor(() => expect(onResult).toHaveBeenCalledWith({ ok: true }));
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });

    it("keeps the dialog open on failure, shows the message and turns Cancel into Close", async () => {
      const user = userEvent.setup();
      const onResult = vi.fn();
      const message = 'Download client "qbit" has 3 active download(s).';
      render(
        <RequestHarness
          onResult={onResult}
          request={() => ({
            title: "Disable qbit?",
            description: "Downloads stop.",
            confirmLabel: "Disable",
            action: () => Promise.reject(new ApiError(409, "conflict", message)),
          })}
        />,
      );

      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(screen.getByRole("button", { name: "Disable" }));

      expect(await screen.findByRole("alert")).toHaveTextContent(message);
      expect(screen.getByRole("dialog", { name: "Disable qbit?" })).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Disable" })).toBeDisabled();
      expect(screen.queryByRole("button", { name: "Cancel" })).not.toBeInTheDocument();
      expect(onResult).not.toHaveBeenCalled();

      await user.click(screen.getByRole("button", { name: "Close" }));
      await waitFor(() =>
        expect(onResult).toHaveBeenCalledWith({
          ok: false,
          error: expect.any(ConfirmCancelledError) as unknown,
        }),
      );
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });

    it("keeps focus on the pending confirm while the action runs, and runs it once", async () => {
      const user = userEvent.setup();
      const write = gate();
      const action = vi.fn(() => write.wait);
      render(
        <RequestHarness
          onResult={vi.fn()}
          request={() => ({
            title: "Delete qbit?",
            description: "Gone for good.",
            confirmLabel: "Delete",
            action,
          })}
        />,
      );

      await user.click(screen.getByRole("button", { name: "open" }));
      const pending = screen.getByRole("button", { name: "Delete" });
      await user.click(pending);

      // A disabled button drops focus to the page behind the modal; an
      // aria-disabled one keeps it inside the dialog.
      expect(pending).toBeEnabled();
      expect(pending).toHaveFocus();
      await user.click(pending);
      await user.keyboard("{Enter}");
      expect(action).toHaveBeenCalledTimes(1);

      write.open();
      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    });

    it("moves focus to Close when the action fails", async () => {
      const user = userEvent.setup();
      render(
        <RequestHarness
          onResult={vi.fn()}
          request={() => ({
            title: "Disable qbit?",
            description: "Downloads stop.",
            confirmLabel: "Disable",
            action: () => Promise.reject(new ApiError(409, "conflict", "busy")),
          })}
        />,
      );

      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(screen.getByRole("button", { name: "Disable" }));

      await screen.findByRole("alert");
      expect(screen.getByRole("button", { name: "Close" })).toHaveFocus();
    });

    it("keeps focus on a delete's pending confirm, then moves it to Close when refused", async () => {
      const user = userEvent.setup();
      const write = gate();
      render(
        <RequestHarness
          onResult={vi.fn()}
          request={() => ({ ...DELETE_TITLE, action: () => write.wait })}
        />,
      );

      await user.click(screen.getByRole("button", { name: "open" }));
      const pending = screen.getByRole("button", { name: "Delete movie" });
      await user.click(pending);
      expect(pending).toBeEnabled();
      expect(pending).toHaveFocus();

      write.fail(new ApiError(409, "conflict", "busy"));
      await screen.findByRole("alert");
      expect(screen.getByRole("button", { name: "Close" })).toHaveFocus();
    });

    it("asks again when the action resolves to another question", async () => {
      const user = userEvent.setup();
      const onResult = vi.fn();
      const second = vi.fn(() => Promise.resolve());
      const next = gate<PlainConfirm>();
      render(
        <RequestHarness
          onResult={onResult}
          request={() => ({ title: "Get 1?", confirmLabel: "Get 1", action: () => next.wait })}
        />,
      );

      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(screen.getByRole("button", { name: "Get 1" }));
      next.open({ title: "Get 66?", confirmLabel: "Get 66", action: second });

      const again = await screen.findByRole("dialog", { name: "Get 66?" });
      expect(again).toHaveAttribute("aria-busy", "false");
      expect(screen.getByRole("button", { name: "Cancel" })).toHaveFocus();
      expect(second).not.toHaveBeenCalled();
      expect(onResult).not.toHaveBeenCalled();
      await user.click(screen.getByRole("button", { name: "Get 66" }));

      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
      expect(second).toHaveBeenCalledTimes(1);
      expect(onResult).toHaveBeenCalledTimes(1);
      expect(onResult).toHaveBeenCalledWith(expect.objectContaining({ ok: true }));
    });

    it("rejects as cancelled when the second question is cancelled", async () => {
      const user = userEvent.setup();
      const onResult = vi.fn();
      render(
        <RequestHarness
          onResult={onResult}
          request={() => ({
            title: "Get 1?",
            confirmLabel: "Get 1",
            action: () => Promise.resolve({ title: "Get 66?" }),
          })}
        />,
      );

      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(screen.getByRole("button", { name: "Get 1" }));
      await screen.findByRole("dialog", { name: "Get 66?" });
      await user.click(screen.getByRole("button", { name: "Cancel" }));

      await waitFor(() =>
        expect(onResult).toHaveBeenCalledWith({
          ok: false,
          error: expect.any(ConfirmCancelledError) as unknown,
        }),
      );
    });

    it("shows a generic message for a failure that is not a server error", async () => {
      const user = userEvent.setup();
      render(
        <RequestHarness
          onResult={vi.fn()}
          request={() => ({
            title: "Disable qbit?",
            description: "Downloads stop.",
            confirmLabel: "Disable",
            action: () => Promise.reject(new TypeError("Failed to fetch")),
          })}
        />,
      );

      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(screen.getByRole("button", { name: "Disable" }));

      expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong.");
      expect(screen.getByRole("alert")).not.toHaveTextContent("Failed to fetch");
    });

    it("rejects a replaced confirm with its action's error", async () => {
      const user = userEvent.setup();
      let confirm: UseConfirmDialog["confirm"] | null = null;
      render(
        <ExposedHarness
          expose={(next) => {
            confirm = next;
          }}
        />,
      );
      const open = (request: ConfirmRequest) => {
        if (!confirm) {
          throw new Error("harness not mounted");
        }
        return confirm(request);
      };
      const write = gate();
      const failure = new ApiError(500, "error", "boom");

      let first: Promise<unknown> = Promise.resolve();
      act(() => {
        first = open({
          title: "Delete qbit?",
          description: "Gone for good.",
          confirmLabel: "Delete",
          action: () => write.wait,
        });
      });
      const settled = first.then(
        () => "resolved",
        (error: unknown) => error,
      );
      await user.click(await screen.findByRole("button", { name: "Delete" }));
      act(() => {
        void open({
          title: "Delete sab?",
          description: "Gone for good.",
          confirmLabel: "Delete",
        }).catch(() => undefined);
      });
      write.fail(failure);

      await expect(settled).resolves.toBe(failure);
      expect(screen.getByRole("dialog", { name: "Delete sab?" })).toBeInTheDocument();
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    });

    it("ignores Escape while the action runs", async () => {
      const user = userEvent.setup();
      const onResult = vi.fn();
      const write = gate();
      render(
        <RequestHarness
          onResult={onResult}
          request={() => ({
            title: "Delete qbit?",
            description: "Gone for good.",
            confirmLabel: "Delete",
            action: () => write.wait,
          })}
        />,
      );

      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(screen.getByRole("button", { name: "Delete" }));
      await user.keyboard("{Escape}");

      expect(screen.getByRole("dialog", { name: "Delete qbit?" })).toBeInTheDocument();
      write.open();
      await waitFor(() =>
        expect(onResult).toHaveBeenCalledWith(expect.objectContaining({ ok: true })),
      );
    });

    it("hands the action the checkbox choices as they stand on confirm", async () => {
      const user = userEvent.setup();
      const action = vi.fn(() => Promise.resolve());
      render(
        <RequestHarness
          onResult={vi.fn()}
          request={() => ({
            ...DELETE_FILE,
            checkbox: { label: "Delete from disk", checked: true },
            action,
          })}
        />,
      );
      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(await screen.findByRole("checkbox", { name: "Blocklist this release" }));
      await user.click(screen.getByRole("button", { name: "Delete file" }));

      await waitFor(() =>
        expect(action).toHaveBeenCalledWith({
          checkbox: true,
          extraCheckbox: true,
          takeover: false,
        }),
      );
    });
  });

  describe("returnFocus", () => {
    function renderWithTargets(request: () => ConfirmRequest) {
      render(
        <>
          <button type="button">row menu</button>
          <button type="button">fallback</button>
          <RequestHarness onResult={vi.fn()} request={request} />
        </>,
      );
    }

    it("focuses its unconfirmed target after a cancel", async () => {
      const user = userEvent.setup();
      renderWithTargets(() => ({
        title: "Delete qbit?",
        description: "Gone for good.",
        confirmLabel: "Delete",
        returnFocus: (confirmed) => screen.getByText(confirmed ? "fallback" : "row menu"),
      }));

      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(screen.getByRole("button", { name: "Cancel" }));

      await waitFor(() => expect(screen.getByText("row menu")).toHaveFocus());
    });

    it("focuses its confirmed target after the action succeeds", async () => {
      const user = userEvent.setup();
      renderWithTargets(() => ({
        title: "Delete qbit?",
        description: "Gone for good.",
        confirmLabel: "Delete",
        action: () => Promise.resolve(),
        returnFocus: (confirmed) => screen.getByText(confirmed ? "fallback" : "row menu"),
      }));

      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(screen.getByRole("button", { name: "Delete" }));

      await waitFor(() => expect(screen.getByText("fallback")).toHaveFocus());
    });

    it.each([
      [
        "a cancel while loading",
        () => new Promise<PlainConfirm>(() => {}),
        (user: ReturnType<typeof userEvent.setup>) =>
          user.click(screen.getByRole("button", { name: "Cancel" })),
      ],
      ["a failed load", () => Promise.reject(new Error("lookup failed")), () => Promise.resolve()],
    ])("focuses the loader's target after %s", async (_name, load, end) => {
      const user = userEvent.setup();
      renderWithTargets(() => ({
        title: "Get all?",
        load,
        returnFocus: () => screen.getByText("row menu"),
      }));

      await user.click(screen.getByRole("button", { name: "open" }));
      await end(user);

      await waitFor(() => expect(screen.getByText("row menu")).toHaveFocus());
    });

    it("focuses its unconfirmed target when Close follows a failure", async () => {
      const user = userEvent.setup();
      renderWithTargets(() => ({
        title: "Delete qbit?",
        description: "Gone for good.",
        confirmLabel: "Delete",
        action: () => Promise.reject(new ApiError(409, "conflict", "busy")),
        returnFocus: (confirmed) => screen.getByText(confirmed ? "fallback" : "row menu"),
      }));

      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(screen.getByRole("button", { name: "Delete" }));
      await user.click(await screen.findByRole("button", { name: "Close" }));

      await waitFor(() => expect(screen.getByText("row menu")).toHaveFocus());
    });
  });

  describe("with a loader", () => {
    it("shows a checking state with Confirm disabled until the options load", async () => {
      const user = userEvent.setup();
      const onResult = vi.fn();
      const load = gate<{ title: string; description: string; confirmLabel: string }>();
      render(
        <RequestHarness
          onResult={onResult}
          request={() => ({ title: "Allow local network", load: () => load.wait })}
        />,
      );

      await user.click(screen.getByRole("button", { name: "open" }));
      const checking = screen.getByRole("dialog", { name: "Allow local network" });
      expect(checking).toHaveTextContent("Checking what this change affects…");
      expect(checking).toHaveAttribute("aria-busy", "true");
      expect(screen.getByRole("button", { name: "Confirm" })).toBeDisabled();

      load.open({
        title: "Block 2 connections?",
        description: "They stop.",
        confirmLabel: "Block",
      });
      await user.click(await screen.findByRole("button", { name: "Block" }));

      await waitFor(() => expect(onResult).toHaveBeenCalledWith({ ok: true }));
    });

    it("closes and rejects with the load error when the options fail to load", async () => {
      const user = userEvent.setup();
      const onResult = vi.fn();
      const failure = new Error("lookup failed");
      render(
        <RequestHarness
          onResult={onResult}
          request={() => ({ title: "Allow local network", load: () => Promise.reject(failure) })}
        />,
      );

      await user.click(screen.getByRole("button", { name: "open" }));

      await waitFor(() => expect(onResult).toHaveBeenCalledWith({ ok: false, error: failure }));
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });

    it("closes and rejects when the loader throws before returning a promise", async () => {
      const user = userEvent.setup();
      const onResult = vi.fn();
      const failure = new Error("lookup failed");
      render(
        <RequestHarness
          onResult={onResult}
          request={() => ({
            title: "Allow local network",
            load: () => {
              throw failure;
            },
          })}
        />,
      );

      await user.click(screen.getByRole("button", { name: "open" }));

      await waitFor(() => expect(onResult).toHaveBeenCalledWith({ ok: false, error: failure }));
      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    });

    it("cancelling while loading rejects as cancelled and drops the late options", async () => {
      const user = userEvent.setup();
      const onResult = vi.fn();
      const load = gate<{ title: string; description: string; confirmLabel: string }>();
      render(
        <RequestHarness
          onResult={onResult}
          request={() => ({ title: "Allow local network", load: () => load.wait })}
        />,
      );

      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(screen.getByRole("button", { name: "Cancel" }));
      load.open({ title: "Block?", description: "They stop.", confirmLabel: "Block" });

      await waitFor(() =>
        expect(onResult).toHaveBeenCalledWith({
          ok: false,
          error: expect.any(ConfirmCancelledError) as unknown,
        }),
      );
      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
      expect(screen.queryByRole("button", { name: "Block" })).not.toBeInTheDocument();
      expect(onResult).toHaveBeenCalledTimes(1);
    });
  });

  describe("while it closes", () => {
    const PLAIN: PlainConfirm = {
      title: "Stop 2 downloads?",
      description: "Their files go too.",
      confirmLabel: "Stop them",
      cancelLabel: "Keep them",
      tone: "primary",
      icon: ShieldX,
    };

    it.each<[string, ConfirmRequest, string]>([
      ["a confirmed question", PLAIN, "Stop them"],
      ["a cancelled question", PLAIN, "Keep them"],
      ["a confirmed delete", DELETE_TITLE, "Delete movie"],
      ["a cancelled delete", DELETE_FILE, "Cancel"],
      [
        "a question cancelled as it loads",
        { title: "Allow local network", tone: "primary", load: () => new Promise(() => {}) },
        "Cancel",
      ],
    ])("shows what %s showed", async (_case, request, press) => {
      holdClosing();
      const user = userEvent.setup();
      const onResult = vi.fn();
      render(<RequestHarness onResult={onResult} request={() => request} />);
      await user.click(screen.getByRole("button", { name: "open" }));
      const dialog = screen.getByRole("dialog");
      const drawn = () => ({
        surface: dialog.className,
        title: within(dialog).getByRole("heading").textContent,
        buttons: within(dialog)
          .getAllByRole("button")
          .map((button) => [button.textContent, button.className])
          .filter(([name]) => name !== "Close"),
      });
      const open = drawn();

      await user.click(within(dialog).getByRole("button", { name: press }));

      await waitFor(() => expect(dialog).toHaveAttribute("data-state", "closed"));
      expect(drawn()).toEqual(open);
      expect(onResult).toHaveBeenCalledOnce();
    });

    it("answers nothing more, whatever is pressed", async () => {
      holdClosing();
      const user = userEvent.setup({ pointerEventsCheck: 0 });
      const onResult = vi.fn();
      const action = vi.fn(() => Promise.resolve());
      render(<RequestHarness onResult={onResult} request={() => ({ ...PLAIN, action })} />);
      await user.click(screen.getByRole("button", { name: "open" }));
      const dialog = screen.getByRole("dialog");
      await user.click(within(dialog).getByRole("button", { name: "Keep them" }));
      expect(dialog).toHaveAttribute("data-state", "closed");

      await user.click(within(dialog).getByRole("button", { name: "Stop them" }));
      await user.click(within(dialog).getByRole("button", { name: "Keep them" }));

      expect(action).not.toHaveBeenCalled();
      expect(onResult).toHaveBeenCalledOnce();
    });

    it("asks the next question with nothing of the one before", async () => {
      holdClosing();
      const user = userEvent.setup({ pointerEventsCheck: 0 });
      const requests: ConfirmRequest[] = [DELETE_TITLE, PLAIN];
      render(<RequestHarness onResult={vi.fn()} request={() => requests.shift() ?? PLAIN} />);
      await user.click(screen.getByRole("button", { name: "open" }));
      await user.click(screen.getByRole("button", { name: "Cancel" }));

      await user.click(screen.getByRole("button", { name: "open", hidden: true }));

      const dialog = screen.getByRole("dialog", { name: "Stop 2 downloads?" });
      expect(dialog).toHaveAttribute("data-state", "open");
      expect(within(dialog).queryByRole("checkbox")).toBeNull();
    });
  });
});

describe("ConfirmDialog palette A contrast", () => {
  it("keeps the confirm button's label at AA at rest and hovered", async () => {
    render(<Harness onResult={() => {}} />);
    await userEvent.click(screen.getByRole("button", { name: "open" }));
    const confirm = classesOf(screen.getByRole("button", { name: "Confirm" }));
    for (const [state, variants] of AT_REST_AND_HOVERED) {
      expectText(`confirm button ${state}`, confirm, ["--card"], { variants });
    }
  });
});
