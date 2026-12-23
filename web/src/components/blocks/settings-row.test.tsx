import { describe, expect, it } from "vitest";
import { screen } from "@testing-library/react";
import { Rss } from "lucide-react";

import { RowTile, SettingsRow } from "@/components/blocks/settings-row";
import { THIS_DEVICE } from "@/lib/status/chip";
import { sitOutChip } from "@/lib/status/connections";
import { renderWithProviders } from "@/test/render";

const BENCHED = sitOutChip("timed_out");

describe("SettingsRow", () => {
  it("is one link to its page, named by its title and its line", () => {
    renderWithProviders(
      <SettingsRow
        leading={<RowTile icon={Rss} />}
        title="Sources"
        detail="3 healthy"
        to="/admin/settings/sources"
      />,
    );

    const link = screen.getByRole("link");
    expect(link).toHaveAccessibleName("Sources 3 healthy");
    expect(link).toHaveAttribute("href", "/admin/settings/sources");
    expect(screen.getByText("3 healthy")).toBeInTheDocument();
  });

  it("with onOpen is one button carrying its open state, its tag after the title", () => {
    const opened: string[] = [];
    renderWithProviders(
      <SettingsRow
        leading={<RowTile icon={Rss} />}
        title="HD English"
        tag="Movies"
        detail="720p–1080p"
        onOpen={() => opened.push("HD English")}
        expanded={false}
      />,
    );

    const button = screen.getByRole("button");
    expect(button).toHaveAccessibleName("HD English Movies 720p–1080p");
    expect(button).toHaveAttribute("aria-expanded", "false");
    button.click();
    expect(opened).toEqual(["HD English"]);
  });

  it("keeps its controls beside the link, never inside it", () => {
    renderWithProviders(
      <SettingsRow
        leading={<RowTile icon={Rss} />}
        title="Sources"
        detail="RuTracker benched"
        to="/admin/settings/sources"
        actions={<button type="button">Test RuTracker</button>}
      />,
    );

    const button = screen.getByRole("button", { name: "Test RuTracker" });
    expect(screen.getByRole("link").contains(button)).toBe(false);
    expect(screen.getByRole("link")).toHaveTextContent("RuTracker benched");
  });

  it("without a page is no link, and shows its chip and its error", () => {
    renderWithProviders(
      <SettingsRow
        leading={<RowTile icon={Rss} />}
        title="Safari on iPhone"
        chip={THIS_DEVICE}
        detail="Active now"
        error={<p role="alert">It failed</p>}
      />,
    );

    expect(screen.queryByRole("link")).toBeNull();
    expect(screen.getByText("This device")).toBeInTheDocument();
    expect(screen.getByRole("alert")).toHaveTextContent("It failed");
  });

  it("as an option, gives its title regular weight and its controls a 16 px inset below lg", () => {
    renderWithProviders(
      <SettingsRow
        leading={null}
        title="API-key signing secret"
        detail="Its value is never shown"
        actions={<span>Loaded</span>}
        option
      />,
    );

    expect(screen.getByText("API-key signing secret")).not.toHaveClass("font-medium");
    expect(screen.getByText("API-key signing secret")).toHaveClass("lg:font-medium");
    expect(screen.getByText("Loaded").parentElement).toHaveClass("pr-4");
  });

  it("puts a broken thing's reason in red above its line, on a red tile", () => {
    const { container } = renderWithProviders(
      <SettingsRow
        leading={<RowTile icon={Rss} failing />}
        title="RuTracker"
        chip={BENCHED}
        reason="Benched after 3 timeouts in a row"
        detail="Since 09:40"
      />,
    );

    expect(screen.getByText("Benched after 3 timeouts in a row")).toHaveClass("text-status-failed");
    expect(container.querySelector("[aria-hidden].bg-status-failed-soft")).not.toBeNull();
  });

  it("puts a reason that is no failure in the muted colour", () => {
    renderWithProviders(
      <SettingsRow
        leading={<RowTile icon={Rss} />}
        title="RuTracker"
        chip={sitOutChip("challenged")}
        reason="Blocked by the site's bot protection; cider never works around it"
        reasonTone="off"
        detail="Since 23 Nov"
      />,
    );

    expect(
      screen.getByText("Blocked by the site's bot protection; cider never works around it"),
    ).toHaveClass("text-muted-foreground");
  });
});
