import type { ReactNode } from "react";
import type { UseQueryResult } from "@tanstack/react-query";

import { SaveBar } from "@/components/blocks/save-bar";
import { LoadFailed } from "@/routes/admin/settings/connection-rows";

/** A restarting form's save bar, which gives way to the restart banner while cider restarts. */
export function RestartSaveBar({
  form,
  onDiscard,
}: {
  form: { isDirty: boolean; isSaving: boolean; saveError: string | null; restarting: boolean };
  onDiscard: () => void;
}) {
  return (
    <SaveBar
      isDirty={form.isDirty && !form.restarting}
      isSaving={form.isSaving}
      error={form.saveError}
      onDiscard={onDiscard}
      restarts
    />
  );
}

/**
 * A settings form's read: the failure with Retry, `loading` until the form is ready, then
 * `children` with the settings read.
 */
export function SettingsLoad<T>({
  query,
  isReady,
  loading,
  fallback,
  children,
}: {
  query: UseQueryResult<T>;
  isReady: boolean;
  loading: ReactNode;
  fallback: string;
  children: (settings: T) => ReactNode;
}) {
  if (query.error) {
    return (
      <LoadFailed
        error={query.error}
        fallback={fallback}
        // refetch never rejects; a failure lands in query.error again.
        onRetry={() => void query.refetch()}
      />
    );
  }
  return !isReady || query.data === undefined ? loading : children(query.data);
}
