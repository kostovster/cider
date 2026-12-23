import { useMemo, type ReactNode } from "react";
import { Film } from "lucide-react";

import { api, isLibraryOff, type MovieView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { downloadProgressByMovie } from "@/lib/queueProgress";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { useLibraryList, useListSort } from "@/hooks/useLibraryList";
import { useMinuteTick } from "@/hooks/useMinuteTick";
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
  MOVIE_LENSES,
  MOVIE_SORTS,
  movieNames,
  moviesSubtitle,
  sortMovies,
  type MovieSort,
} from "@/routes/admin/movies/movie-list";
import { MovieList } from "@/routes/admin/movies/movie-rows";

function MoviesBody({
  visible,
  sort,
  layout,
  grouped,
  zero,
}: {
  visible: readonly MovieView[];
  sort: MovieSort;
  layout: Layout;
  grouped: boolean;
  zero: ReactNode;
}) {
  useMinuteTick();
  const queue = useQueueContext();
  const progress = useMemo(() => downloadProgressByMovie(queue ?? []), [queue]);
  const movies = useMemo(() => sortMovies(visible, sort), [visible, sort]);
  if (movies.length === 0) {
    return zero;
  }
  return (
    <MovieList movies={movies} sort={sort} layout={layout} grouped={grouped} progress={progress} />
  );
}

/** Movies: the library with its lenses, the missing ones grouped by why they have no file. */
export function Movies() {
  const layout = useLayout();
  const list = useLibraryList({
    queryKey: queryKeys.movies(),
    queryFn: (signal) => api.listMovies(signal),
    lenses: MOVIE_LENSES,
    nameOf: movieNames,
  });
  const [sort, setSort] = useListSort(MOVIE_SORTS);
  const all = list.query.data;

  if (isLibraryOff(list.query.error)) {
    return <LibraryOffPage media="movies" />;
  }
  return (
    <ContentContainer>
      <LibraryHeader
        layout={layout}
        title="Movies"
        kind="movie"
        addLabel="Add movie"
        description={all === undefined ? undefined : moviesSubtitle(all)}
      />
      <LibraryControls
        list={list}
        placeholder="Search movies"
        sort={{ options: MOVIE_SORTS, value: sort, onChange: setSort }}
      />
      <LibraryListState
        query={list.query}
        libraryEmpty={(all ?? []).length === 0}
        noun="movies"
        firstRun={
          <LibraryFirstRun
            icon={Film}
            kind="movie"
            title="No movies yet"
            description="Add your first title and cider will monitor, grab, and import it."
            addLabel="Add movie"
          />
        }
      >
        <MoviesBody
          visible={list.visible}
          sort={sort}
          layout={layout}
          grouped={list.lens === "missing"}
          zero={<ZeroResults icon={Film} kind="movie" list={list} />}
        />
      </LibraryListState>
    </ContentContainer>
  );
}
