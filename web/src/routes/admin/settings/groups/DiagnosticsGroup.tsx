import { useQuery } from "@tanstack/react-query";

import { api, errorMessage } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { factChip } from "@/lib/status/chip";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { KeyRound } from "lucide-react";

import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { StatusChip } from "@/components/primitives/status-chip";
import { Skeleton } from "@/components/ui/skeleton";

const SOURCE_COPY = new Map<string, Readonly<Record<Layout, string>>>([
  ["loaded", { phone: "Loaded", desktop: "Loaded from disk" }],
  ["generated", { phone: "Created", desktop: "Created on first start" }],
]);

const DETAIL: Readonly<Record<Layout, string>> = {
  desktop: "Signs API keys. Never shown.",
  phone: "Never shown",
};

const TITLE: Readonly<Record<Layout, string>> = {
  desktop: "API-key signing secret",
  phone: "Signing secret",
};

/** The API-key signing secret's status: whether it is in use and how it was resolved, never its value. */
export function DiagnosticsGroup() {
  const layout = useLayout();
  const status = useQuery({
    queryKey: queryKeys.securityStatus(),
    queryFn: ({ signal }) => api.getSecurityStatus(signal),
  });
  const pepper = status.data?.api_key_pepper;

  const chip = pepper ? (
    <StatusChip
      status={
        pepper.present
          ? factChip("available", SOURCE_COPY.get(pepper.source)?.[layout] ?? pepper.source)
          : factChip("missing", "Not set")
      }
    />
  ) : status.isPending ? (
    <Skeleton aria-label="Loading" className="h-6 w-24 rounded-full" />
  ) : null;

  return (
    <div className={SETTINGS_CARD}>
      <SettingsRow
        leading={<RowTile icon={KeyRound} />}
        title={TITLE[layout]}
        detail={
          status.isError ? (
            <span role="alert" className="whitespace-normal text-status-failed">
              {errorMessage(status.error, "Couldn't read the signing secret's status.")}
            </span>
          ) : (
            <span className="whitespace-normal">{DETAIL[layout]}</span>
          )
        }
        actions={chip}
        option
      />
    </div>
  );
}
