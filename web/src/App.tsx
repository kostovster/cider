import { Routes, Route, Navigate, useLocation, useSearchParams } from "react-router";
import { Toaster } from "sonner";

import { useTheme } from "@/components/primitives/use-theme";
import { titlePath } from "@/lib/titlePath";
import { AdminShell } from "@/routes/admin/Shell";
import { RequireAdmin } from "@/routes/admin/RequireAdmin";
import { Movies } from "@/routes/admin/Movies";
import { MovieDetail } from "@/routes/admin/MovieDetail";
import { Series } from "@/routes/admin/Series";
import { SeriesDetail } from "@/routes/admin/SeriesDetail";
import { Artists } from "@/routes/admin/Artists";
import { ArtistDetail } from "@/routes/admin/ArtistDetail";
import { AlbumDetail } from "@/routes/admin/AlbumDetail";
import { Home } from "@/routes/admin/Home";
import { Downloads } from "@/routes/admin/Downloads";
import { Requests } from "@/routes/admin/requests/Requests";
import { ScanReview } from "@/routes/admin/library/ScanReview";
import { SettingsLayout } from "@/routes/admin/settings/SettingsLayout";
import { SETTINGS_ROOT, settingsHref, settingsSection } from "@/routes/admin/settings/sections";
import { Index as SettingsIndex } from "@/routes/admin/settings/sections/Index";
import { Account, AccountPassword } from "@/routes/admin/settings/sections/Account";
import { Sources } from "@/routes/admin/settings/sections/Sources";
import { Downloading } from "@/routes/admin/settings/sections/Downloading";
import { MediaStorage } from "@/routes/admin/settings/sections/MediaStorage";
import { BrowseRootsPage } from "@/routes/admin/settings/BrowseRootsCard";
import { CleanupPage } from "@/routes/admin/settings/CleanupCard";
import { RootFolderPage } from "@/routes/admin/settings/groups/RootFoldersGroup";
import { LibraryScanPage } from "@/routes/admin/settings/ScanCard";
import { PlexCleanup } from "@/routes/admin/settings/sections/PlexCleanup";
import { Quality } from "@/routes/admin/settings/sections/Quality";
import { UsersAccess } from "@/routes/admin/settings/sections/UsersAccess";
import { UserPage } from "@/routes/admin/settings/groups/UsersGroup";
import { NetworkSecurity } from "@/routes/admin/settings/sections/NetworkSecurity";
import { Blocklist } from "@/routes/admin/settings/Blocklist";
import { NotFound, RequestNotFound } from "@/routes/NotFound";
import { RequestShell } from "@/routes/request/Shell";
import { RequireRequestUser } from "@/routes/request/RequireRequestUser";
import { Login } from "@/routes/request/Login";
import { Browse } from "@/routes/request/Browse";
import {
  MovieDetail as RequestMovieDetail,
  SeriesDetail as RequestSeriesDetail,
} from "@/routes/request/Detail";
import { MyRequests } from "@/routes/request/MyRequests";
import { Account as RequestAccount } from "@/routes/request/Account";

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

const ALBUM_ID = /^\d+$/;

// `/admin/artists/:id?album=<id>` names an album, which has a page of its own.
function ArtistRoute() {
  const album = useSearchParams()[0].get("album");
  return album !== null && ALBUM_ID.test(album) ? (
    <Navigate to={titlePath("album", Number(album))} replace />
  ) : (
    <ArtistDetail />
  );
}

const ACCOUNT_PATH = settingsSection("account").path;

// An old path's `?lens=` and `#anchor` still mean what they meant on its new page.
function RedirectKeepingQuery({ to }: { to: string }) {
  const { search, hash } = useLocation();
  return <Navigate to={`${to}${search}${hash}`} replace />;
}

// Toasts sit bottom-centre, clear of the phone tab bar and the home indicator.
const TOAST_OFFSET = { bottom: "var(--toast-bottom)" } as const;
// A notice's button is a 44 px target on the phone, over sonner's own more specific 24 px.
const TOAST_OPTIONS = {
  classNames: { actionButton: "max-lg:h-11! max-lg:px-4! max-lg:text-small!" },
} as const;

export function App() {
  const { resolvedTheme } = useTheme();
  return (
    <>
      <Routes>
        <Route path="/" element={<Navigate to="/admin" replace />} />
        <Route
          path="/admin/*"
          element={
            <RequireAdmin>
              <AdminShell />
            </RequireAdmin>
          }
        >
          <Route index element={<Home />} />
          <Route path="downloads" element={<Downloads />} />
          <Route path="movies" element={<Movies />} />
          <Route path="movies/:id" element={<MovieDetail />} />
          <Route path="series" element={<Series />} />
          <Route path="series/:id" element={<SeriesDetail />} />
          <Route path="artists" element={<Artists />} />
          <Route path="artists/:id" element={<ArtistRoute />} />
          <Route path="albums/:id" element={<AlbumDetail />} />
          <Route path="requests" element={<Requests />} />
          <Route path="upcoming" element={<RedirectKeepingQuery to="/admin" />} />
          <Route path="library/review" element={<ScanReview />} />
          <Route path="account" element={<RedirectKeepingQuery to={ACCOUNT_PATH} />} />
          <Route path="settings" element={<SettingsLayout />}>
            <Route index element={<SettingsIndex />} />
            <Route path="account" element={<Account />} />
            <Route path="account/password" element={<AccountPassword />} />
            <Route path="sources" element={<Sources />} />
            <Route path="downloading" element={<Downloading />} />
            <Route path="library" element={<MediaStorage />} />
            <Route path="library/root-folders/:id" element={<RootFolderPage />} />
            <Route path="library/scan" element={<LibraryScanPage />} />
            <Route path="library/cleanup" element={<CleanupPage />} />
            <Route path="library/browse-roots" element={<BrowseRootsPage />} />
            <Route path="plex" element={<PlexCleanup />} />
            <Route path="quality" element={<Quality />} />
            <Route path="access" element={<UsersAccess />} />
            <Route path="access/users/:id" element={<UserPage />} />
            <Route path="network" element={<NetworkSecurity />} />
            <Route path="blocklist" element={<Blocklist />} />
            <Route path="profile" element={<RedirectKeepingQuery to={ACCOUNT_PATH} />} />
            {LEGACY_SETTINGS_REDIRECTS.map(([from, to]) => (
              <Route key={from} path={from} element={<Navigate to={to} replace />} />
            ))}
            <Route path="*" element={<Navigate to={SETTINGS_ROOT} replace />} />
          </Route>
          <Route path="*" element={<Navigate to="/admin" replace />} />
        </Route>
        <Route path="/request" element={<Login />} />
        <Route path="/request/*" element={<RequestShell />}>
          <Route element={<RequireRequestUser />}>
            <Route path="browse" element={<Browse />} />
            <Route path="browse/movies/:tmdbId" element={<RequestMovieDetail />} />
            <Route path="browse/series/:tvdbId" element={<RequestSeriesDetail />} />
            <Route path="me" element={<MyRequests />} />
            <Route path="account" element={<RequestAccount />} />
          </Route>
          <Route path="*" element={<RequestNotFound />} />
        </Route>
        <Route path="*" element={<NotFound />} />
      </Routes>
      <Toaster
        theme={resolvedTheme}
        richColors
        position="bottom-center"
        offset={TOAST_OFFSET}
        mobileOffset={TOAST_OFFSET}
        toastOptions={TOAST_OPTIONS}
      />
    </>
  );
}
