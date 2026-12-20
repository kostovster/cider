import type { CleanupSettingsView } from "@/lib/api";

export type CleanupMode = "off" | "report" | "delete";

export function cleanupMode(settings: CleanupSettingsView): CleanupMode {
  if (!settings.enabled) return "off";
  return settings.report_only ? "report" : "delete";
}
