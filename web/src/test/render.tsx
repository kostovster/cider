import type { ReactElement } from "react";
import { render, type RenderResult } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryRouter, Route, Routes, type InitialEntry } from "react-router";
import { RouterProvider } from "react-router/dom";

import { queryKeys } from "@/lib/queryKeys";
import { UnsavedChangesProvider } from "@/components/primitives/unsaved-changes";
import { appRoutes } from "@/router";
import { AdminShell } from "@/routes/admin/Shell";
import { RequireAdmin } from "@/routes/admin/RequireAdmin";
import { QueueSocketProvider } from "@/routes/admin/queueSocket";

/** A query client that retries no query or mutation, so a failed answer shows at once. */
export function testQueryClient(): QueryClient {
  return new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
}

const CALENDAR_WINDOW = queryKeys.calendarEntries({ start: "2026-12-01", end: "2026-12-29" });

export function clientHoldingHome(): QueryClient {
  const queryClient = testQueryClient();
  queryClient.setQueryData(queryKeys.home(), {});
  queryClient.setQueryData(CALENDAR_WINDOW, []);
  return queryClient;
}

export function staleHomeReads(queryClient: QueryClient): { home: boolean; calendar: boolean } {
  return {
    home: queryClient.getQueryState(queryKeys.home())?.isInvalidated ?? false,
    calendar: queryClient.getQueryState(CALENDAR_WINDOW)?.isInvalidated ?? false,
  };
}

function renderInDataRouter(
  tree: ReactElement,
  { initialEntries, queryClient }: { initialEntries: InitialEntry[]; queryClient: QueryClient },
): RenderResult {
  const router = createMemoryRouter(
    appRoutes(<UnsavedChangesProvider>{tree}</UnsavedChangesProvider>),
    { initialEntries },
  );
  return render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
}

// Render `ui` under the app's data router (so `useBlocker` works) and the unsaved-changes provider, as `main.tsx` mounts them, at `initialEntries`.
export function renderWithProviders(
  ui: ReactElement,
  initialEntries: InitialEntry[] = ["/"],
  { queryClient = testQueryClient() }: { queryClient?: QueryClient } = {},
): RenderResult {
  return renderInDataRouter(<QueueSocketProvider enabled={false}>{ui}</QueueSocketProvider>, {
    initialEntries,
    queryClient,
  });
}

// Mount `AdminShell` inside a routed tree with lightweight stand-ins for the real feature pages, so the shell's `NavLink`/outlet/breadcrumb wiring is exercised without dragging every page's data fetching into a shell test.
export function renderAdminShell(initialEntries: InitialEntry[] = ["/admin"]): RenderResult {
  return renderInDataRouter(
    <Routes>
      <Route
        path="/admin/*"
        element={
          <RequireAdmin>
            <AdminShell />
          </RequireAdmin>
        }
      >
        <Route index element={<div>Home page</div>} />
        <Route path="movies" element={<div>Movies page</div>} />
        <Route path="movies/:id" element={<div>Movie detail page</div>} />
      </Route>
    </Routes>,
    { initialEntries, queryClient: testQueryClient() },
  );
}
