import { useMemo } from "react";
import { Film } from "lucide-react";

import { api, type MovieView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { downloadProgressByMovie } from "@/lib/queueProgress";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { useLibraryList, useListSort } from "@/hooks/useLibraryList";
import {
  LibraryControls,
  LibraryFirstRun,
  LibraryHeader,
  LibraryListState,
  ZeroResults,
} from "@/components/blocks/library-controls";
import { ContentContainer } from "@/components/primitives/content-container";
import { useQueueContext } from "@/routes/admin/queueSocket";
import {
  MOVIE_LENSES,
  MOVIE_SORTS,
  movieMatches,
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
  onClear,
}: {
  visible: readonly MovieView[];
  sort: MovieSort;
  layout: Layout;
  grouped: boolean;
  onClear: () => void;
}) {
  const { items: queue } = useQueueContext();
  const progress = useMemo(() => downloadProgressByMovie(queue ?? []), [queue]);
  const movies = useMemo(() => sortMovies(visible, sort), [visible, sort]);
  if (movies.length === 0) {
    return <ZeroResults icon={Film} noun="movies" onClear={onClear} />;
  }
  return (
    <MovieList movies={movies} sort={sort} layout={layout} grouped={grouped} progress={progress} />
  );
}

/** Movies: the library with its lenses, the missing ones grouped by why they have no file. */
export function Movies() {
  const layout = useLayout();
  const list = useLibraryList({
    queryKey: queryKeys.movies({}),
    queryFn: (signal) => api.listMovies({}, signal),
    lenses: MOVIE_LENSES,
    matches: movieMatches,
  });
  const [sort, setSort] = useListSort(MOVIE_SORTS);
  const all = list.query.data;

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
          onClear={list.clear}
        />
      </LibraryListState>
    </ContentContainer>
  );
}
