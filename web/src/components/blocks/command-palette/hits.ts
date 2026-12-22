import type { kindThumb } from "@/components/primitives/kind-thumb";

export type ThumbKind = Parameters<typeof kindThumb>[0];

export function caption(...parts: (string | number | null | undefined)[]): string {
  return parts.filter((part) => part !== null && part !== undefined && part !== "").join(" · ");
}

interface GroupQuery {
  isLoading: boolean;
  error: Error | null;
  refetch: () => Promise<unknown>;
}

export function groupState(queries: readonly GroupQuery[]) {
  return {
    loading: queries.some((query) => query.isLoading),
    error: queries.find((query) => query.error !== null)?.error ?? null,
    retry: () => {
      // refetch never rejects; a failure renders the group's error state again.
      for (const query of queries) {
        void query.refetch();
      }
    },
  };
}
