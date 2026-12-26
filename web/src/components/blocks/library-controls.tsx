import type { ReactNode } from "react";
import type { UseQueryResult } from "@tanstack/react-query";
import { ArrowUpDown, Check, Plus, Search, type LucideIcon } from "lucide-react";

import { errorMessage } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { cn } from "@/lib/utils";
import { useUiStore } from "@/store";
import type { AddTitleKind } from "@/store/add-title";
import type { Layout } from "@/hooks/useLayout";
import type { LibraryList, SortOption } from "@/hooks/useLibraryList";
import { LensChips } from "@/components/blocks/lens-chips";
import { EmptyState } from "@/components/primitives/empty-state";
import { ErrorState } from "@/components/primitives/error-state";
import { PageHeader } from "@/components/primitives/page-header";
import { PHONE_ICON_BUTTON } from "@/components/primitives/phone-search";
import { PhoneSearchContext } from "@/components/primitives/phone-search-context";
import { WRAPPING_ACTION } from "@/components/primitives/row-action";
import { TableSkeleton } from "@/components/primitives/skeletons";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Input } from "@/components/ui/input";

function SortMenu<S extends string>({
  options,
  value,
  onChange,
}: {
  options: readonly SortOption<S>[];
  value: S;
  onChange: (value: S) => void;
}) {
  const label = options.find((o) => o.value === value)?.label ?? "";
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          variant="outline"
          aria-label={`Sort: ${label}`}
          className="ml-auto size-11 p-0 text-body has-[>svg]:px-0 lg:h-9 lg:w-auto lg:has-[>svg]:px-3.5"
        >
          <ArrowUpDown className="size-5 lg:size-4" aria-hidden />
          <span className="max-lg:hidden">{label}</span>
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        {options.map((option) => (
          <DropdownMenuItem key={option.value} onSelect={() => onChange(option.value)}>
            <Check className={cn(option.value === value ? "visible" : "invisible")} aria-hidden />
            {option.label}
            {option.value === value ? <span className="sr-only">(selected)</span> : null}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

interface LibrarySort<S extends string> {
  readonly options: readonly SortOption<S>[];
  readonly value: S;
  readonly onChange: (value: S) => void;
}

/**
 * A library list's page header. Below `lg` its title row carries Add alone, the list's own
 * search standing in for the global one; from `lg` the description and `actions`, else Add.
 */
export function LibraryHeader({
  layout,
  title,
  kind,
  addLabel,
  description,
  actions,
}: {
  layout: Layout;
  title: string;
  kind: AddTitleKind;
  addLabel: string;
  description?: ReactNode;
  actions?: ReactNode;
}) {
  const openAddModal = useUiStore((s) => s.openAddModal);
  const handleAdd = () => openAddModal(kind);
  if (layout === "phone") {
    return (
      <PhoneSearchContext.Provider value={null}>
        <PageHeader
          title={title}
          phoneActions={
            <button
              type="button"
              aria-label={addLabel}
              onClick={handleAdd}
              className={PHONE_ICON_BUTTON}
            >
              <Plus className="size-5.5" aria-hidden />
            </button>
          }
        />
      </PhoneSearchContext.Provider>
    );
  }
  return (
    <PageHeader
      title={title}
      description={description}
      actions={
        actions ?? (
          <Button className="h-9 px-3.5 text-body has-[>svg]:px-3.5" onClick={handleAdd}>
            <Plus className="size-4" aria-hidden />
            {addLabel}
          </Button>
        )
      }
    />
  );
}

/** An empty library's first run: what it holds once a title is added, and Add. */
export function LibraryFirstRun({
  icon,
  kind,
  title,
  description,
  addLabel,
}: {
  icon: LucideIcon;
  kind: AddTitleKind;
  title: string;
  description: string;
  addLabel: string;
}) {
  const openAddModal = useUiStore((s) => s.openAddModal);
  return (
    <EmptyState
      icon={icon}
      variant="first-run"
      title={title}
      description={description}
      action={
        <Button className={cn(WRAPPING_ACTION, "max-lg:px-4")} onClick={() => openAddModal(kind)}>
          {addLabel}
        </Button>
      }
    />
  );
}

/** A library list's search field, its sort menu when it has a sort, and its lens chips. */
export function LibraryControls<T, V extends string, S extends string>({
  list,
  placeholder,
  sort,
}: {
  list: LibraryList<T, V>;
  placeholder: string;
  sort?: LibrarySort<S>;
}) {
  return (
    <div className="mt-2 flex flex-wrap items-center gap-x-2 gap-y-2 lg:mt-6 lg:mb-4 lg:gap-x-3 xl:flex-nowrap">
      <div className="relative flex-1 xl:w-70 xl:flex-none">
        <Search
          className="pointer-events-none absolute top-1/2 left-3.25 size-5 -translate-y-1/2 text-muted-foreground lg:left-3 lg:size-4"
          aria-hidden
        />
        <Input
          type="search"
          aria-label={placeholder}
          placeholder={placeholder}
          value={list.search}
          onChange={(event) => list.setSearch(event.target.value)}
          className="pl-10 lg:pl-9"
        />
      </div>
      {sort === undefined ? null : (
        <div className="xl:order-last xl:ml-auto">
          <SortMenu {...sort} />
        </div>
      )}
      <LensChips
        label="Show"
        lenses={list.chips}
        value={list.lens}
        onChange={list.setLens}
        className="basis-full max-lg:mb-2 max-lg:basis-[calc(100%+1rem)] xl:basis-auto"
      />
    </div>
  );
}

/** A library list while it loads, after it failed, or as the empty library's `firstRun`. */
export function LibraryListState({
  query,
  libraryEmpty,
  noun,
  firstRun,
  children,
}: {
  query: UseQueryResult<unknown[]>;
  libraryEmpty: boolean;
  noun: string;
  firstRun: ReactNode;
  children: ReactNode;
}) {
  if (query.isPending) {
    return <TableSkeleton columns={4} />;
  }
  if (query.isError) {
    return (
      <ErrorState
        message={errorMessage(query.error, `Failed to load ${noun}.`)}
        // refetch never rejects: a failed retry lands in the query's error state.
        onRetry={() => void query.refetch()}
      />
    );
  }
  return libraryEmpty ? firstRun : children;
}

const NOUN: Readonly<Record<AddTitleKind, string>> = {
  movie: "movies",
  series: "series",
  artist: "artists",
};

function nothingFound(kind: AddTitleKind, words: string): string {
  // The Music list searches the artists alone, so an album the library has finds nothing there.
  return kind === "artist" ? `No artist matches “${words}”` : `“${words}” is not in your library`;
}

/**
 * A list whose lens and search match nothing. Words the library has nothing under offer Add
 * with them; words with matches in another lens offer the first lens, which keeps them all;
 * without words the lens alone is empty, with Clear filters.
 */
export function ZeroResults<T, V extends string>({
  icon,
  kind,
  list,
}: {
  icon: LucideIcon;
  kind: AddTitleKind;
  list: LibraryList<T, V>;
}) {
  const openAddModal = useUiStore((s) => s.openAddModal);
  const words = list.search.trim();
  if (words === "") {
    return (
      <EmptyState
        icon={icon}
        title="No matches"
        description={`No ${NOUN[kind]} match the current filters.`}
        action={
          <Button
            variant="outline"
            className={cn(WRAPPING_ACTION, "max-lg:px-4")}
            onClick={list.clear}
          >
            Clear filters
          </Button>
        }
      />
    );
  }
  const [everything] = list.chips;
  const elsewhere = everything?.count ? everything : null;
  const lens = list.chips.find((chip) => chip.value === list.lens);
  return (
    <EmptyState
      icon={icon}
      title={elsewhere ? `No match under ${lens?.label ?? ""}` : nothingFound(kind, words)}
      action={
        <div className="flex flex-col gap-2 lg:flex-row lg:justify-center">
          {elsewhere ? (
            <Button
              variant="outline"
              className={WRAPPING_ACTION}
              onClick={() => list.setLens(elsewhere.value)}
            >
              {`Show ${formatCount(elsewhere.count ?? 0)} in ${elsewhere.label}`}
            </Button>
          ) : (
            <Button
              className="max-w-full min-w-0 shrink max-lg:h-11"
              onClick={() => openAddModal(kind, words)}
            >
              <span className="truncate">{`Add “${words}”`}</span>
            </Button>
          )}
          <Button variant="ghost" className={WRAPPING_ACTION} onClick={() => list.setSearch("")}>
            Clear search
          </Button>
        </div>
      }
    />
  );
}
