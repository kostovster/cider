import { useState } from "react";
import { describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";
import { QueryClient } from "@tanstack/react-query";

import type { SeriesAliasView, SeriesView } from "@/lib/api";
import { SeriesAliasesDialog } from "@/components/blocks/series-aliases-dialog";
import { queryKeys } from "@/lib/queryKeys";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { apiError, makeSeriesDetailView, makeSeriesView } from "@/test/fixtures";

const ILIAD: SeriesAliasView = { title: "Great Greek Myths The Iliad", year: 2019 };
const ODYSSEY: SeriesAliasView = { title: "Great Greek Myths The Odyssey", year: null };

function Host({ series }: { series: SeriesView }) {
  const [open, setOpen] = useState(true);
  return open ? (
    <SeriesAliasesDialog series={series} onClose={() => setOpen(false)} />
  ) : (
    <p>Dialog closed</p>
  );
}

function renderDialog(
  aliases: SeriesAliasView[],
  queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } }),
) {
  const series = makeSeriesView({ id: 26, title: "Great Greek Myths", year: 2016, aliases });
  renderWithProviders(
    <>
      <Host series={series} />
      <Toaster />
    </>,
    ["/"],
    { queryClient },
  );
  return series;
}

function servePut(answer: () => Response = () => HttpResponse.json(makeSeriesView())): {
  bodies: unknown[];
} {
  const sent = { bodies: [] as unknown[] };
  server.use(
    http.put("/api/series/26/aliases", async ({ request }) => {
      sent.bodies.push(await request.json());
      return answer();
    }),
  );
  return sent;
}

describe("SeriesAliasesDialog", () => {
  it("lists the series' release names, each with its year or none", async () => {
    renderDialog([ILIAD, ODYSSEY]);

    const dialog = await screen.findByRole("dialog", { name: "Release names" });
    expect(within(dialog).getByRole("textbox", { name: "Release name 1" })).toHaveValue(
      "Great Greek Myths The Iliad",
    );
    expect(within(dialog).getByRole("textbox", { name: "Year 1" })).toHaveValue("2019");
    expect(within(dialog).getByRole("textbox", { name: "Release name 2" })).toHaveValue(
      "Great Greek Myths The Odyssey",
    );
    expect(within(dialog).getByRole("textbox", { name: "Year 2" })).toHaveValue("");
  });

  it("saves the names through PUT, a year as a number and an empty year left out", async () => {
    const sent = servePut();
    renderDialog([]);
    const dialog = await screen.findByRole("dialog", { name: "Release names" });

    await userEvent.click(within(dialog).getByRole("button", { name: "Add a name" }));
    await userEvent.type(
      within(dialog).getByRole("textbox", { name: "Release name 1" }),
      "Great Greek Myths The Iliad",
    );
    await userEvent.type(within(dialog).getByRole("textbox", { name: "Year 1" }), "2019");
    await userEvent.click(within(dialog).getByRole("button", { name: "Add a name" }));
    await userEvent.type(
      within(dialog).getByRole("textbox", { name: "Release name 2" }),
      "Great Greek Myths The Odyssey",
    );
    await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));

    expect(await screen.findByText("Release names saved")).toBeInTheDocument();
    expect(screen.getByText("Dialog closed")).toBeInTheDocument();
    expect(sent.bodies).toEqual([
      {
        aliases: [
          { title: "Great Greek Myths The Iliad", year: 2019 },
          { title: "Great Greek Myths The Odyssey" },
        ],
      },
    ]);
  });

  it("clears every name with an empty list", async () => {
    const sent = servePut();
    renderDialog([ILIAD]);
    const dialog = await screen.findByRole("dialog", { name: "Release names" });

    await userEvent.click(within(dialog).getByRole("button", { name: "Remove release name 1" }));
    expect(within(dialog).getByText("No release names yet.")).toBeInTheDocument();
    await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));

    await screen.findByText("Dialog closed");
    expect(sent.bodies).toEqual([{ aliases: [] }]);
  });

  it("shows a refused save's message inside the dialog and keeps it open, the names as typed", async () => {
    const message =
      '"Great Greek Myths The Iliad" names the same releases as series 31, "Great Greek Myths"';
    servePut(() => apiError(409, "conflict", message));
    renderDialog([ILIAD]);
    const dialog = await screen.findByRole("dialog", { name: "Release names" });

    await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));

    expect(await within(dialog).findByRole("alert")).toHaveTextContent(message);
    expect(screen.getByRole("dialog", { name: "Release names" })).toBeInTheDocument();
    expect(within(dialog).getByRole("textbox", { name: "Release name 1" })).toHaveValue(
      "Great Greek Myths The Iliad",
    );
    expect(screen.queryByText("Release names saved")).not.toBeInTheDocument();
  });

  it("refuses a year that is not four digits, or a blank name, and sends nothing", async () => {
    const sent = servePut();
    renderDialog([]);
    const dialog = await screen.findByRole("dialog", { name: "Release names" });

    await userEvent.click(within(dialog).getByRole("button", { name: "Add a name" }));
    await userEvent.type(within(dialog).getByRole("textbox", { name: "Year 1" }), "19");
    await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));

    expect(await within(dialog).findByText("Enter the name")).toBeInTheDocument();
    expect(within(dialog).getByText("A four-digit year, or leave it empty")).toBeInTheDocument();
    expect(sent.bodies).toEqual([]);
  });

  it("offers no more rows once 16 names are listed", async () => {
    renderDialog(
      Array.from({ length: 15 }, (_, i) => ({
        title: `Great Greek Myths Part ${i + 1}`,
        year: null,
      })),
    );
    const dialog = await screen.findByRole("dialog", { name: "Release names" });

    await userEvent.click(within(dialog).getByRole("button", { name: "Add a name" }));

    expect(within(dialog).getByRole("textbox", { name: "Release name 16" })).toBeInTheDocument();
    expect(within(dialog).queryByRole("button", { name: "Add a name" })).not.toBeInTheDocument();
    expect(
      within(dialog).getByText("A series takes at most 16 release names."),
    ).toBeInTheDocument();
  });

  it("puts the saved names on the series page's cache and re-reads the series lists", async () => {
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const before = makeSeriesDetailView({
      series: makeSeriesView({ id: 26, title: "Great Greek Myths", missing_episodes: 7 }),
    });
    queryClient.setQueryData(queryKeys.series(26), before);
    queryClient.setQueryData(queryKeys.seriesList({}), [before.series]);
    servePut(() =>
      HttpResponse.json(makeSeriesView({ id: 26, missing_episodes: 0, aliases: [ILIAD] })),
    );
    renderDialog([], queryClient);
    const dialog = await screen.findByRole("dialog", { name: "Release names" });

    await userEvent.click(within(dialog).getByRole("button", { name: "Add a name" }));
    await userEvent.type(
      within(dialog).getByRole("textbox", { name: "Release name 1" }),
      "Great Greek Myths The Iliad",
    );
    await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
    await screen.findByText("Dialog closed");

    await waitFor(() =>
      expect(queryClient.getQueryState(queryKeys.seriesList({}))?.isInvalidated).toBe(true),
    );
    expect(queryClient.getQueryData(queryKeys.series(26))).toEqual({
      ...before,
      series: { ...before.series, aliases: [ILIAD] },
    });
  });
});
