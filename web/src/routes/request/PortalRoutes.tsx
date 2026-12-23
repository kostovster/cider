import { Route, Routes } from "react-router";

import { RequestNotFound } from "@/routes/NotFound";
import { Account } from "@/routes/request/Account";
import { Browse } from "@/routes/request/Browse";
import { MovieDetail, SeriesDetail } from "@/routes/request/Detail";
import { Login } from "@/routes/request/Login";
import { MyRequests } from "@/routes/request/MyRequests";
import { RequireRequestUser } from "@/routes/request/RequireRequestUser";
import { RequestShell } from "@/routes/request/Shell";

/** Every page under `/request`: the sign-in, a page of its own, and the portal's pages. */
export function PortalRoutes() {
  return (
    <Routes>
      <Route index element={<Login />} />
      <Route element={<RequestShell />}>
        <Route element={<RequireRequestUser />}>
          <Route path="browse" element={<Browse />} />
          <Route path="browse/movies/:tmdbId" element={<MovieDetail />} />
          <Route path="browse/series/:tvdbId" element={<SeriesDetail />} />
          <Route path="me" element={<MyRequests />} />
          <Route path="account" element={<Account />} />
        </Route>
        <Route path="*" element={<RequestNotFound />} />
      </Route>
    </Routes>
  );
}
