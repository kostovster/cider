/**
 * Downloading settings section: the download clients, what
 * happens after a download, and a summary linking to the blocklist page.
 */
import { SettingsGroup } from "@/components/blocks/settings-group";
import { AfterDownloadGroup } from "@/routes/admin/settings/groups/AfterDownloadGroup";
import { BlocklistSummary } from "@/routes/admin/settings/groups/BlocklistSummary";
import { DownloadClientsGroup } from "@/routes/admin/settings/groups/DownloadClientsGroup";

export function Downloading() {
  return (
    <div className="flex flex-col gap-6 lg:gap-8">
      <DownloadClientsGroup />
      <SettingsGroup anchor="after-download" title="After download" drawn>
        <AfterDownloadGroup />
      </SettingsGroup>
      <SettingsGroup anchor="blocklist-summary" title="Blocklist" drawn>
        <BlocklistSummary />
      </SettingsGroup>
    </div>
  );
}
