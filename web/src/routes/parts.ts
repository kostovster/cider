/** The parts of the app that come in files of their own. */
import { lazyPart } from "@/lib/lazyPart";

export const adminPart = lazyPart(
  async () => (await import("@/routes/admin/AdminRoutes")).AdminRoutes,
);

export const settingsPart = lazyPart(
  async () => (await import("@/routes/admin/settings/SettingsRoutes")).SettingsRoutes,
);

export const portalPart = lazyPart(
  async () => (await import("@/routes/request/PortalRoutes")).PortalRoutes,
);

/** Fetches the parts the page at `pathname` is made of, before anything is drawn. */
export function loadOpeningParts(pathname: string): void {
  const [, app, area] = pathname.split("/");
  if (app === "request") {
    void portalPart.loadAhead();
  } else if (app === "" || app === "admin") {
    void adminPart.loadAhead();
    if (area === "settings") {
      void settingsPart.loadAhead();
    }
  }
}
