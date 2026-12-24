import { useEffect, useId, useRef, useState, type SubmitEvent } from "react";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Search } from "lucide-react";

import { api } from "@/lib/api";
import type { ReviewItemView, ReviewPage } from "@/lib/api";
import type { Layout } from "@/hooks/useLayout";
import { queryKeys } from "@/lib/queryKeys";
import { searchSeed } from "@/lib/scanReview";
import { cn } from "@/lib/utils";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";

// The server takes a title of 1 to 200 characters once trimmed.
const MAX_QUERY = 200;

function withItem(page: ReviewPage | undefined, item: ReviewItemView): ReviewPage | undefined {
  return page && { ...page, items: page.items.map((row) => (row.id === item.id ? item : row)) };
}

/**
 * Search another title for a row: closed, a link-styled row; open, a title
 * field whose search replaces the row's candidates.
 */
export function SearchAnotherTitle({
  item,
  layout,
  open,
  onOpenChange,
}: {
  item: ReviewItemView;
  layout: Layout;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const queryClient = useQueryClient();
  const [query, setQuery] = useState(() => searchSeed(item));
  const input = useRef<HTMLInputElement>(null);
  const inputId = useId();

  const search = useMutation({
    mutationFn: (title: string) => api.searchScanReview(item.id, title),
    onSuccess: (view) => {
      queryClient.setQueryData<ReviewPage>(queryKeys.scanReview(), (page) => withItem(page, view));
      queryClient.setQueryData<ReviewItemView>(queryKeys.scanReviewItem(view.id), (row) =>
        row === undefined ? undefined : view,
      );
      onOpenChange(false);
    },
  });

  useEffect(() => {
    if (open) input.current?.focus();
  }, [open]);

  if (!open) {
    return (
      <button
        type="button"
        onClick={() => onOpenChange(true)}
        className="flex h-12 w-full items-center gap-3 px-4 text-left text-body font-medium text-link focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset"
      >
        <Search className="size-4" aria-hidden />
        Search another title
      </button>
    );
  }

  const title = query.trim();
  const handleSubmit = (event: SubmitEvent) => {
    event.preventDefault();
    if (title !== "") search.mutate(title);
  };
  const phone = layout === "phone";
  return (
    <form
      onSubmit={handleSubmit}
      className="flex flex-col gap-2 p-4"
      aria-label="Search another title"
    >
      <label htmlFor={inputId} className="text-small font-medium">
        Search another title
      </label>
      <div className="flex flex-wrap gap-2">
        <Input
          id={inputId}
          ref={input}
          value={query}
          maxLength={MAX_QUERY}
          onChange={(event) => setQuery(event.target.value)}
          className="min-w-0 flex-1 basis-48"
        />
        <Button
          type="submit"
          disabled={title === "" || search.isPending}
          className={cn(phone && "h-11 px-4 text-body-m")}
        >
          {search.isPending ? "Searching…" : "Search"}
        </Button>
        <Button
          type="button"
          variant="ghost"
          onClick={() => onOpenChange(false)}
          className={cn(phone && "h-11 px-4 text-body-m")}
        >
          Cancel
        </Button>
      </div>
      {search.isError ? (
        <RowError error={search.error} fallback="The search could not be run." />
      ) : null}
    </form>
  );
}
