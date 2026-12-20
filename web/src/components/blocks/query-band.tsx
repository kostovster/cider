/**
 * QueryBand. The per-query error-card isolation
 * pattern for detail-page bands. A detail route fans out into several
 * independent queries (detail, files/episodes, history, releases); a failure in
 * any one must degrade only its own band, never blank the whole route.
 *
 * It complements — does not replace — the
 * render-crash `ErrorBoundary`: this is the data-error path, that is the
 * render-throw catch-all.
 */
import type { ReactNode } from "react";

import { errorMessage } from "@/lib/api";
import { ErrorState } from "@/components/primitives/error-state";

/** The slice of a TanStack Query result a band needs to render its three states. */
export interface BandQuery<T> {
  data: T | undefined;
  isPending: boolean;
  error: unknown;
  refetch: () => unknown;
}

export interface QueryBandProps<T> {
  query: BandQuery<T>;
  /** Loading slot — typically a content-shaped skeleton for this band. */
  loading?: ReactNode;
  /** The error card's headline; the card's default when omitted. */
  title?: ReactNode;
  /** Generic message when the error is not an `ApiError`. */
  fallbackMessage?: string;
  /** Retry button label on the isolated error card. */
  retryLabel?: string;
  /** Rendered with the resolved data once the query succeeds. */
  children: (data: T) => ReactNode;
}

export function QueryBand<T>({
  query,
  loading = null,
  title,
  fallbackMessage = "Something went wrong loading this section.",
  retryLabel,
  children,
}: QueryBandProps<T>) {
  if (query.error) {
    return (
      <ErrorState
        title={title}
        message={errorMessage(query.error, fallbackMessage)}
        // refetch never rejects; a failure renders this error state again.
        onRetry={() => void query.refetch()}
        {...(retryLabel === undefined ? {} : { retryLabel })}
      />
    );
  }

  if (query.isPending) {
    return <>{loading}</>;
  }

  // `isPending` is false and there is no error: TanStack guarantees `data` is
  // present, but the type stays `T | undefined`. Render nothing rather than
  // assert — a band with undefined data simply has no content to show.
  if (query.data === undefined) {
    return <>{loading}</>;
  }

  return <>{children(query.data)}</>;
}
