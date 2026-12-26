import { Check } from "lucide-react";

import { Checkbox } from "@/components/ui/checkbox";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { cn } from "@/lib/utils";
import { cutoffOptionsFor, type TierLadder } from "@/routes/admin/settings/quality-profile-schema";

interface QualityPolicyFieldsProps {
  ladder: TierLadder;
  idPrefix: string;
  allowed: readonly string[];
  cutoff: string;
  // null hides the switch: no search looks for a better copy of music.
  upgrade: { allowed: boolean; onChange: (allowed: boolean) => void } | null;
  allowedError?: string | undefined;
  cutoffError?: string | undefined;
  onToggleTier: (tier: string) => void;
  onCutoffChange: (tier: string) => void;
}

const GRID_SOURCES = [
  { tier: "BluRay", label: "Blu-ray" },
  { tier: "WebDl", label: "WEB-DL" },
  { tier: "UnknownSource", label: "Unknown source" },
] as const;

const GRID_RESOLUTIONS = ["2160p", "1080p", "720p", "480p"] as const;

// The two video tiers with no resolution, in the grid's last row.
const OTHER_TIERS = ["Unknown", "Sdtv"] as const;

const CELL = "h-12 px-4 text-left align-middle";

const UPGRADE_HELP =
  "Switched on, cider searches daily for a copy ranked higher, up to this quality, and deletes the file it replaces once the better copy is recorded.";

function TierGrid({
  ladder,
  allowed,
  onToggleTier,
}: Pick<QualityPolicyFieldsProps, "ladder" | "allowed" | "onToggleTier">) {
  const box = (tier: string) => (
    <Checkbox
      checked={allowed.includes(tier)}
      onCheckedChange={() => onToggleTier(tier)}
      aria-label={ladder.label(tier)}
    />
  );
  return (
    <div className="overflow-hidden rounded-lg border border-border">
      <table className="w-full table-fixed text-body">
        <thead>
          <tr className="border-b border-border text-small text-muted-foreground">
            <th scope="col" className={cn(CELL, "w-20 lg:w-24")}>
              <span className="sr-only">Resolution</span>
            </th>
            {GRID_SOURCES.map((source) => (
              <th
                key={source.tier}
                scope="col"
                // The dialog breaks long words anywhere; a source name breaks only between words.
                className={cn(CELL, "font-normal wrap-normal")}
              >
                {source.label}
              </th>
            ))}
          </tr>
        </thead>
        <tbody className="[&>tr+tr]:border-t [&>tr+tr]:border-border">
          {GRID_RESOLUTIONS.map((resolution) => (
            <tr key={resolution}>
              <th scope="row" className={cn(CELL, "font-medium")}>
                {resolution}
              </th>
              {GRID_SOURCES.map((source) => {
                const tier = `${source.tier}${resolution}`;
                return (
                  <td key={tier} className={CELL}>
                    {ladder.tiers.includes(tier) ? (
                      // The cell is the box's tap target below `lg`, as the Other row's labels are.
                      <label className="-mx-4 flex min-h-11 items-center px-4 lg:min-h-0">
                        {box(tier)}
                      </label>
                    ) : null}
                  </td>
                );
              })}
            </tr>
          ))}
          <tr>
            <th scope="row" className={cn(CELL, "font-medium")}>
              Other
            </th>
            <td colSpan={GRID_SOURCES.length} className={CELL}>
              <span className="flex flex-wrap items-center gap-x-6 gap-y-2">
                {OTHER_TIERS.map((tier) => (
                  <label key={tier} className="flex min-h-11 items-center gap-2 lg:min-h-0">
                    {box(tier)}
                    <span aria-hidden>{ladder.label(tier)}</span>
                  </label>
                ))}
              </span>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  );
}

function TierToggles({
  ladder,
  allowed,
  onToggleTier,
}: Pick<QualityPolicyFieldsProps, "ladder" | "allowed" | "onToggleTier">) {
  return (
    <div className="flex flex-wrap gap-2">
      {[...ladder.tiers].reverse().map((tier) => {
        const selected = allowed.includes(tier);
        return (
          <button
            key={tier}
            type="button"
            aria-pressed={selected}
            onClick={() => onToggleTier(tier)}
            className={cn(
              "inline-flex items-center gap-1 rounded-sm px-2.5 py-1 font-mono text-[0.6875rem] transition-colors max-lg:min-h-11",
              "focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none",
              selected
                ? "bg-status-available-soft text-foreground"
                : "bg-secondary text-muted-on-fill hover:text-foreground",
            )}
          >
            {selected ? <Check className="size-3 text-status-available" aria-hidden /> : null}
            {ladder.label(tier)}
          </button>
        );
      })}
    </div>
  );
}

/**
 * A quality profile's tiers and cutoff, as controlled fields: a video ladder as a
 * resolution by source grid with Unknown and SDTV apart, an audio one as toggles.
 */
export function QualityPolicyFields({
  ladder,
  idPrefix,
  allowed,
  cutoff,
  upgrade,
  allowedError,
  cutoffError,
  onToggleTier,
  onCutoffChange,
}: QualityPolicyFieldsProps) {
  const cutoffOptions = cutoffOptionsFor(ladder, allowed);
  const cutoffHelpId = `${idPrefix}-cutoff-help`;
  const upgradeHelpId = `${idPrefix}-upgrade-help`;
  const cutoffSelect = (
    <Select value={cutoff} onValueChange={onCutoffChange} disabled={cutoffOptions.length === 0}>
      <SelectTrigger
        id={`${idPrefix}-cutoff`}
        className={upgrade === null ? "w-full" : "w-56"}
        {...(upgrade === null ? { "aria-describedby": cutoffHelpId } : {})}
      >
        <SelectValue placeholder="Select a tier" />
      </SelectTrigger>
      <SelectContent>
        {cutoffOptions.map((tier) => (
          <SelectItem key={tier} value={tier}>
            {ladder.label(tier)}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
  const cutoffErrorLine = cutoffError ? (
    <p className="text-[12px] text-status-failed">{cutoffError}</p>
  ) : null;

  return (
    <>
      <fieldset className="flex flex-col gap-2">
        <legend className="mb-2 text-body font-medium">Grab</legend>
        {upgrade === null ? (
          <TierToggles ladder={ladder} allowed={allowed} onToggleTier={onToggleTier} />
        ) : (
          <TierGrid ladder={ladder} allowed={allowed} onToggleTier={onToggleTier} />
        )}
        <p className="text-small text-muted-foreground">Releases outside these are skipped.</p>
        {allowedError ? <p className="text-[12px] text-status-failed">{allowedError}</p> : null}
      </fieldset>

      {upgrade === null ? (
        <div className="flex flex-col gap-1.5">
          <label htmlFor={`${idPrefix}-cutoff`} className="text-body font-medium text-foreground">
            Upgrade until
          </label>
          {cutoffSelect}
          {cutoffErrorLine}
          <p id={cutoffHelpId} className="text-small text-muted-foreground">
            Better copies replace worse ones when found; music has no upgrade search.
          </p>
        </div>
      ) : (
        <div className="flex flex-col gap-1.5">
          <div data-slot="upgrade-line" className="flex items-center gap-3">
            <label htmlFor={`${idPrefix}-cutoff`} className="text-body font-medium text-foreground">
              Upgrade until
            </label>
            {cutoffSelect}
            <label className="ml-auto flex min-h-11 items-center lg:min-h-0">
              <Switch
                checked={upgrade.allowed}
                onCheckedChange={upgrade.onChange}
                aria-label="Allow upgrades"
                aria-describedby={upgradeHelpId}
              />
            </label>
          </div>
          {cutoffErrorLine}
          <p id={upgradeHelpId} className="text-small text-muted-foreground">
            {UPGRADE_HELP}
          </p>
        </div>
      )}
    </>
  );
}
