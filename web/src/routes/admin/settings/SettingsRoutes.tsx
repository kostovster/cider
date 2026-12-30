import { Navigate, Route, Routes } from "react-router";

import { SETTINGS_ROOT, settingsHref, settingsSection } from "@/lib/settingsSections";
import { RedirectKeepingQuery } from "@/routes/admin/redirect-keeping-query";
import { Blocklist } from "@/routes/admin/settings/Blocklist";
import { BrowseRootsPage } from "@/routes/admin/settings/BrowseRootsCard";
import { LibraryScanPage } from "@/routes/admin/settings/ScanCard";
import { SettingsLayout } from "@/routes/admin/settings/SettingsLayout";
import { CleanupPage } from "@/routes/admin/settings/cleanup/CleanupCard";
import { RootFolderPage } from "@/routes/admin/settings/root-folders/RootFolderPage";
import { Account, AccountPassword } from "@/routes/admin/settings/sections/Account";
import { Downloading } from "@/routes/admin/settings/sections/Downloading";
import { Index } from "@/routes/admin/settings/sections/Index";
import { MediaStorage } from "@/routes/admin/settings/sections/MediaStorage";
import { NetworkSecurity } from "@/routes/admin/settings/sections/NetworkSecurity";
import { PlexCleanup } from "@/routes/admin/settings/sections/PlexCleanup";
import { Quality } from "@/routes/admin/settings/sections/Quality";
import { Sources } from "@/routes/admin/settings/sections/Sources";
import { UsersAccess } from "@/routes/admin/settings/sections/UsersAccess";
import { SubtitlesPage } from "@/routes/admin/settings/subtitles/SubtitlesCard";
import { UserPage } from "@/routes/admin/settings/users/UserPage";

// Settings paths, kept as deep links into the section and group that replaced them.
const LEGACY_SETTINGS_REDIRECTS: ReadonlyArray<readonly [string, string]> = [
  ["connections", settingsSection("sources").path],
  ["indexers", settingsHref("sources", "indexers")],
  ["download-clients", settingsHref("downloading", "download-clients")],
  ["webhooks", settingsHref("network", "local-network")],
  ["root-folders", settingsHref("library", "root-folders")],
  ["profiles", settingsSection("quality").path],
  ["quality-profiles", settingsHref("quality", "quality-profiles")],
  ["metadata-profiles", settingsHref("quality", "metadata-profiles")],
  ["users", settingsHref("access", "users")],
];

/** Every page under `/admin/settings`, and where its earlier paths lead. */
export function SettingsRoutes() {
  return (
    <Routes>
      <Route element={<SettingsLayout />}>
        <Route index element={<Index />} />
        <Route path="account" element={<Account />} />
        <Route path="account/password" element={<AccountPassword />} />
        <Route path="sources" element={<Sources />} />
        <Route path="downloading" element={<Downloading />} />
        <Route path="library" element={<MediaStorage />} />
        <Route path="library/root-folders/:id" element={<RootFolderPage />} />
        <Route path="library/scan" element={<LibraryScanPage />} />
        <Route path="library/subtitles" element={<SubtitlesPage />} />
        <Route path="library/cleanup" element={<CleanupPage />} />
        <Route path="library/browse-roots" element={<BrowseRootsPage />} />
        <Route path="plex" element={<PlexCleanup />} />
        <Route path="quality" element={<Quality />} />
        <Route path="access" element={<UsersAccess />} />
        <Route path="access/users/:id" element={<UserPage />} />
        <Route path="network" element={<NetworkSecurity />} />
        <Route path="blocklist" element={<Blocklist />} />
        <Route
          path="profile"
          element={<RedirectKeepingQuery to={settingsSection("account").path} />}
        />
        {LEGACY_SETTINGS_REDIRECTS.map(([from, to]) => (
          <Route key={from} path={from} element={<Navigate to={to} replace />} />
        ))}
        <Route path="*" element={<Navigate to={SETTINGS_ROOT} replace />} />
      </Route>
    </Routes>
  );
}
