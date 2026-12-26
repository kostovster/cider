import { Navigate, Route, Routes } from "react-router";
import { Toaster } from "sonner";

import { useTheme } from "@/components/primitives/use-theme";
import { useLazyPart } from "@/lib/lazyPart";
import { ADMIN_HOME } from "@/lib/pages";
import { NotFound } from "@/routes/NotFound";
import { ShellSkeleton } from "@/routes/admin/shell/shell-skeleton";
import { adminPart, portalPart } from "@/routes/parts";
import { PortalSkeleton } from "@/routes/request/portal-skeleton";

function Admin() {
  const AdminRoutes = useLazyPart(adminPart);
  return AdminRoutes === null ? <ShellSkeleton /> : <AdminRoutes />;
}

function Portal() {
  const PortalRoutes = useLazyPart(portalPart);
  return PortalRoutes === null ? <PortalSkeleton /> : <PortalRoutes />;
}

// Toasts sit bottom-centre, clear of the phone tab bar and the home indicator.
const TOAST_OFFSET = { bottom: "var(--toast-bottom)" } as const;
// A notice's button is a 44 px target on the phone and grows with the text size, over sonner's
// own more specific 24 px and 12 px.
const TOAST_OPTIONS = {
  classNames: {
    actionButton: "max-lg:h-11! max-lg:px-4! max-lg:text-small! lg:h-6! lg:text-[0.75rem]!",
  },
} as const;

export function App() {
  const { resolvedTheme } = useTheme();
  return (
    <>
      <Routes>
        <Route path="/" element={<Navigate to={ADMIN_HOME} replace />} />
        <Route path="/admin/*" element={<Admin />} />
        <Route path="/request/*" element={<Portal />} />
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
