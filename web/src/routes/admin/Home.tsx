import { useState } from "react";
import { Link } from "react-router";
import { useQuery, type UseQueryResult } from "@tanstack/react-query";
import { Film, MicVocal, PackageOpen, Tv, type LucideIcon } from "lucide-react";

import { api, type SetupStatusView } from "@/lib/api";
import { arrivedTotal, narrowed } from "@/lib/arrived";
import { SETTING_NAMES, SETTING_ROUTE } from "@/lib/attention";
import { dotJoin, formatCount, formatCountOf } from "@/lib/format";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { useHome } from "@/hooks/useHome";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { useLibraryList } from "@/hooks/useLibraryList";
import { useUiStore } from "@/store";
import type { AddTitleKind } from "@/store/add-title";
import { CalendarFeedButton, CalendarFeedRow } from "@/components/blocks/calendar-feed-dialog";
import { LensChips } from "@/components/blocks/lens-chips";
import { SetupWizardGate } from "@/components/blocks/setup-wizard";
import { ContentContainer } from "@/components/primitives/content-container";
import { EmptyState } from "@/components/primitives/empty-state";
import { PageHeader } from "@/components/primitives/page-header";
import { PHONE_ICON_BUTTON } from "@/components/primitives/phone-search";
import { Button } from "@/components/ui/button";
import { ArrivedCard } from "@/routes/admin/home/arrived-card";
import { LibraryPanel, NeedsYou } from "@/routes/admin/home/side-column";
import { UpcomingList } from "@/routes/admin/home/upcoming-list";
import { LENSES, useCalendar, windowsAt } from "@/routes/admin/home/upcoming-reads";
import { SETTINGS_ROOT } from "@/routes/admin/settings/sections";
import { UserAvatar } from "@/routes/admin/shell/user-block";

function HomePhoneActions() {
  return (
    <Link to={SETTINGS_ROOT} aria-label="Settings" className={PHONE_ICON_BUTTON}>
      <UserAvatar />
    </Link>
  );
}

/** The admin front door: what arrived, what is coming, what needs the operator, and the library's numbers. */
export function Home() {
  return (
    <SetupWizardGate phoneActions={<HomePhoneActions />}>
      <HomeContent />
    </SetupWizardGate>
  );
}

// A count is `undefined` until its read answers and `null` once that read failed.
function headerLine({
  layout,
  arrived,
  releases,
}: {
  layout: Layout;
  arrived: number | null | undefined;
  releases: number | null | undefined;
}): string | undefined {
  if (arrived === undefined || releases === undefined) {
    return undefined;
  }
  const coming = (count: number) =>
    layout === "desktop"
      ? formatCountOf(count, { one: "release", many: "releases" })
      : formatCount(count);
  const line = dotJoin([
    arrived ? `${formatCount(arrived)} arrived this week` : null,
    releases === null ? null : `${coming(releases)} in the next 4 weeks`,
  ]);
  return line === "" ? undefined : line;
}

function answered<T>(
  { data, isError }: UseQueryResult<T>,
  count: (data: T) => number,
): number | null | undefined {
  if (data !== undefined) {
    return count(data);
  }
  return isError ? null : undefined;
}

function HomeContent() {
  const layout = useLayout();
  // The windows are fixed at mount: a Home left open past midnight keeps its days until it remounts.
  const [windows] = useState(() => windowsAt(new Date()));
  const home = useHome();
  const next = useLibraryList({
    queryKey: queryKeys.calendarEntries(windows.next),
    queryFn: (signal) => api.calendar(windows.next, signal),
    lenses: LENSES,
  });
  const past = useCalendar(windows.past);
  const after = useCalendar(windows.after);
  const empty = home.data !== undefined && !home.data.library.has_titles;

  const header = (
    <PageHeader
      title="Home"
      description={
        empty
          ? undefined
          : headerLine({
              layout,
              arrived: answered(home, (view) => arrivedTotal(view.arrived)),
              releases: answered(next.query, (items) => items.length),
            })
      }
      actions={layout === "desktop" ? <CalendarFeedButton /> : undefined}
      phoneActions={<HomePhoneActions />}
    />
  );
  const list = empty ? (
    <HomeWelcome />
  ) : (
    <UpcomingList
      next={next.query}
      visible={next.visible}
      past={past}
      after={after}
      lens={next.lens}
      windows={windows}
      layout={layout}
    />
  );
  const chips = empty ? null : (
    <LensChips
      label="Show"
      lenses={next.chips}
      value={next.lens}
      onChange={next.setLens}
      {...(layout === "desktop" ? { className: "mt-6" } : {})}
    />
  );
  const arrived = home.data ? (
    <ArrivedCard arrived={narrowed(home.data.arrived, next.lens)} layout={layout} />
  ) : null;
  const library = <LibraryPanel home={home.data ?? null} layout={layout} />;

  if (layout === "desktop") {
    return (
      <ContentContainer>
        {header}
        {chips}
        <div className="mt-6 grid grid-cols-12 items-start gap-6">
          <div className="col-span-8 flex flex-col gap-4">
            {arrived}
            {list}
          </div>
          <div className="col-span-4 flex flex-col gap-6">
            <NeedsYou home={home} layout={layout} />
            {library}
          </div>
        </div>
      </ContentContainer>
    );
  }
  return (
    <ContentContainer>
      {header}
      <div className="mt-4 flex flex-col gap-4">
        <NeedsYou home={home} layout={layout} />
        {chips}
        {arrived}
        {list}
        {library}
        <CalendarFeedRow />
      </div>
    </ContentContainer>
  );
}

const FIRST_TITLES = [
  { kind: "movie", label: "Add a movie", icon: Film, needs: "has_tmdb_key" },
  { kind: "series", label: "Add a series", icon: Tv, needs: "has_tmdb_key" },
  { kind: "artist", label: "Add an artist", icon: MicVocal, needs: "has_musicbrainz_contact" },
] as const satisfies readonly {
  kind: AddTitleKind;
  label: string;
  icon: LucideIcon;
  needs: keyof SetupStatusView;
}[];

// Only what can work now: the libraries whose key or email is set, else the key itself.
function WelcomeActions({ setup }: { setup: SetupStatusView }) {
  const openAddModal = useUiStore((s) => s.openAddModal);
  const ready = FIRST_TITLES.filter(({ needs }) => setup[needs]);
  if (ready.length === 0) {
    return (
      <Button asChild className="max-lg:h-11">
        <Link to={SETTING_ROUTE}>{SETTING_NAMES.tmdb_api_key.action}</Link>
      </Button>
    );
  }
  return (
    <div className="flex flex-wrap justify-center gap-2">
      {ready.map(({ kind, label, icon: Icon }, index) => (
        <Button
          key={kind}
          variant={index === 0 ? "default" : "outline"}
          className="max-lg:h-11"
          onClick={() => openAddModal(kind)}
        >
          <Icon className="size-4" aria-hidden />
          {label}
        </Button>
      ))}
    </div>
  );
}

function HomeWelcome() {
  const setup = useQuery(queries.setupStatus()).data;
  return (
    <EmptyState
      icon={PackageOpen}
      variant="first-run"
      title="Welcome to cider"
      description="Your library is empty."
      action={setup === undefined ? null : <WelcomeActions setup={setup} />}
    />
  );
}
