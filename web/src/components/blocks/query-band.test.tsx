import { describe, expect, it, vi } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";

import { ApiError } from "@/lib/api";
import { QueryBand } from "@/components/blocks/query-band";

function makeClient() {
  return new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
}

function renderWithClient(ui: React.ReactElement) {
  return render(<QueryClientProvider client={makeClient()}>{ui}</QueryClientProvider>);
}

// Each band is an isolated `QueryBand`, so the failure must not blank the page.
function TwoBandHarness({
  filesFn,
  historyFn,
}: {
  filesFn: () => Promise<string[]>;
  historyFn: () => Promise<string[]>;
}) {
  const files = useQuery({ queryKey: ["files"], queryFn: filesFn });
  const history = useQuery({ queryKey: ["history"], queryFn: historyFn });
  return (
    <div>
      <section aria-label="files-band">
        <QueryBand query={files} loading={<p>loading files</p>}>
          {(rows) => <p>files: {rows.join(",")}</p>}
        </QueryBand>
      </section>
      <section aria-label="history-band">
        <QueryBand query={history} loading={<p>loading history</p>}>
          {(rows) => <p>history: {rows.join(",")}</p>}
        </QueryBand>
      </section>
    </div>
  );
}

describe("QueryBand", () => {
  it("isolates a failing query: the sibling band still renders", async () => {
    renderWithClient(
      <TwoBandHarness
        filesFn={() => Promise.resolve(["a.mkv"])}
        historyFn={() => Promise.reject(new ApiError(500, "internal", "history is down"))}
      />,
    );

    expect(await screen.findByText("files: a.mkv")).toBeInTheDocument();
    // The failing band shows an isolated alert with the ApiError message.
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("history is down");
    // The whole page did not blank — the sibling content is still present.
    expect(screen.getByText("files: a.mkv")).toBeInTheDocument();
  });

  it("retries only the failing query when its Retry is pressed", async () => {
    const user = userEvent.setup();
    let historyCalls = 0;
    const historyFn = vi.fn(() => {
      historyCalls += 1;
      if (historyCalls === 1) {
        return Promise.reject(new ApiError(500, "internal", "transient"));
      }
      return Promise.resolve(["import"]);
    });

    renderWithClient(
      <TwoBandHarness filesFn={() => Promise.resolve(["a.mkv"])} historyFn={historyFn} />,
    );

    await screen.findByRole("alert");
    await user.click(screen.getByRole("button", { name: /retry/i }));

    // The band recovers on retry; the sibling never re-errored.
    expect(await screen.findByText("history: import")).toBeInTheDocument();
    expect(screen.getByText("files: a.mkv")).toBeInTheDocument();
    await waitFor(() => expect(historyCalls).toBe(2));
  });

  it("falls back to a generic message for non-ApiError failures", async () => {
    renderWithClient(
      <TwoBandHarness
        filesFn={() => Promise.resolve(["a.mkv"])}
        historyFn={() => Promise.reject(new Error("raw"))}
      />,
    );

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Something went wrong loading this section.");
  });

  it("heads its error card with the band's title", async () => {
    function Titled() {
      const query = useQuery({
        queryKey: ["titled"],
        queryFn: () => Promise.reject(new ApiError(500, "internal", "database is locked")),
      });
      return (
        <QueryBand query={query} title="Couldn't load the history">
          {() => null}
        </QueryBand>
      );
    }
    renderWithClient(<Titled />);

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Couldn't load the history");
    expect(alert).toHaveTextContent("database is locked");
  });

  it("shows the loading slot while pending", () => {
    renderWithClient(
      <TwoBandHarness
        filesFn={() => new Promise(() => undefined)}
        historyFn={() => new Promise(() => undefined)}
      />,
    );
    expect(screen.getByText("loading files")).toBeInTheDocument();
    expect(screen.getByText("loading history")).toBeInTheDocument();
  });
});
