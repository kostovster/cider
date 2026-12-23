import { useMemo } from "react";
import { Tv } from "lucide-react";

import { api, isLibraryOff } from "@/lib/api";
import { downloadProgressBySeries } from "@/lib/queueProgress";
import { queryKeys } from "@/lib/queryKeys";
import { useLayout } from "@/hooks/useLayout";
import { useLibraryList, useListSort } from "@/hooks/useLibraryList";
import {
  LibraryControls,
  LibraryFirstRun,
  LibraryHeader,
  LibraryListState,
  ZeroResults,
} from "@/components/blocks/library-controls";
import { LibraryOffPage } from "@/components/blocks/library-off";
import { ContentContainer } from "@/components/primitives/content-container";
import { useQueueContext } from "@/routes/admin/queueSocket";
import {
  SERIES_LENSES,
  SERIES_SORTS,
  seriesNames,
  seriesSubtitle,
  sortSeries,
} from "@/routes/admin/series/series-list";
import { SeriesList } from "@/routes/admin/series/series-table";

/** Series: the library with its lenses, next airing first. */
export function Series() {
  const layout = useLayout();
  const now = useMemo(() => new Date(), []);
  const list = useLibraryList({
    queryKey: queryKeys.seriesList({}),
    queryFn: (signal) => api.listSeries({}, signal),
    lenses: SERIES_LENSES,
    nameOf: seriesNames,
  });
  const [sort, setSort] = useListSort(SERIES_SORTS);
  const { items } = useQueueContext();
  const progress = useMemo(() => downloadProgressBySeries(items ?? []), [items]);
  const series = useMemo(() => sortSeries(list.visible, sort), [list.visible, sort]);
  if (isLibraryOff(list.query.error)) {
    return <LibraryOffPage media="tv" />;
  }
  return (
    <ContentContainer>
      <LibraryHeader
        layout={layout}
        title="Series"
        kind="series"
        addLabel="Add series"
        description={list.query.data === undefined ? undefined : seriesSubtitle(list.query.data)}
      />
      <LibraryControls
        list={list}
        placeholder="Search series"
        sort={{ options: SERIES_SORTS, value: sort, onChange: setSort }}
      />
      <LibraryListState
        query={list.query}
        libraryEmpty={(list.query.data ?? []).length === 0}
        noun="series"
        firstRun={
          <LibraryFirstRun
            icon={Tv}
            kind="series"
            title="No series yet"
            description="Add your first series and cider will monitor, grab, and import its episodes."
            addLabel="Add series"
          />
        }
      >
        {series.length === 0 ? (
          <ZeroResults icon={Tv} kind="series" list={list} />
        ) : (
          <SeriesList series={series} sort={sort} layout={layout} progress={progress} now={now} />
        )}
      </LibraryListState>
    </ContentContainer>
  );
}
