import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { QueryClientProvider } from "@tanstack/react-query";
import { createBrowserRouter } from "react-router";
import { RouterProvider } from "react-router/dom";

import { App } from "@/App";
import { ErrorBoundary } from "@/components/ErrorBoundary";
import { UnsavedChangesProvider } from "@/components/primitives/unsaved-changes";
import { createAppQueryClient } from "@/lib/queryClient";
import { notePageLoad } from "@/lib/restart";
import { appRoutes } from "@/router";
import { loadOpeningParts } from "@/routes/parts";
import "@/styles/globals.css";

const queryClient = createAppQueryClient();

const router = createBrowserRouter(
  appRoutes(
    <ErrorBoundary>
      <UnsavedChangesProvider>
        <App />
      </UnsavedChangesProvider>
    </ErrorBoundary>,
  ),
);

const rootEl = document.getElementById("root");
if (!rootEl) {
  throw new Error("missing #root element in index.html");
}

notePageLoad();
loadOpeningParts(window.location.pathname);

createRoot(rootEl).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
);
