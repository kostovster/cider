import { Navigate, Route, Routes, useSearchParams } from "react-router";

import { ContentContainer } from "@/components/primitives/content-container";
import { useLazyPart } from "@/lib/lazyPart";
import { ADMIN_HOME } from "@/lib/pages";
import { settingsSection } from "@/lib/settingsSections";
import { titlePath } from "@/lib/titlePath";
import { AlbumDetail } from "@/routes/admin/AlbumDetail";
import { ArtistDetail } from "@/routes/admin/ArtistDetail";
import { Artists } from "@/routes/admin/Artists";
import { Downloads } from "@/routes/admin/Downloads";
import { Home } from "@/routes/admin/Home";
import { MovieDetail } from "@/routes/admin/MovieDetail";
import { Movies } from "@/routes/admin/Movies";
import { RequireAdmin } from "@/routes/admin/RequireAdmin";
import { Series } from "@/routes/admin/Series";
import { SeriesDetail } from "@/routes/admin/SeriesDetail";
import { AdminShell } from "@/routes/admin/Shell";
import { ScanReview } from "@/routes/admin/library/ScanReview";
import { RedirectKeepingQuery } from "@/routes/admin/redirect-keeping-query";
import { Requests } from "@/routes/admin/requests/Requests";
import { PageSkeleton } from "@/routes/admin/shell/shell-skeleton";
import { settingsPart } from "@/routes/parts";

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

function Settings() {
  const SettingsRoutes = useLazyPart(settingsPart);
  return SettingsRoutes === null ? (
    <ContentContainer>
      <PageSkeleton />
    </ContentContainer>
  ) : (
    <SettingsRoutes />
  );
}

/** Every page under `/admin`, behind the sign-in and inside the shell. */
export function AdminRoutes() {
  return (
    <Routes>
      <Route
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
        <Route path="upcoming" element={<RedirectKeepingQuery to={ADMIN_HOME} />} />
        <Route path="library/review" element={<ScanReview />} />
        <Route
          path="account"
          element={<RedirectKeepingQuery to={settingsSection("account").path} />}
        />
        <Route path="settings/*" element={<Settings />} />
        <Route path="*" element={<Navigate to={ADMIN_HOME} replace />} />
      </Route>
    </Routes>
  );
}
