import { http, HttpResponse } from "msw";

import type { WebhooksSettingsView } from "@/lib/api";
import { apiError } from "@/test/fixtures";
import { server } from "@/test/server";

export const GUARD_SENTENCE =
  "server url host must not be a loopback or private address unless Allow local-network addresses is turned on in Settings → Network";

const ROW: WebhooksSettingsView = {
  allow_private: false,
  import_poll_secs: 15,
  rss_sync_secs: 900,
  rss_min_recheck_secs: 14_400,
  episode_sync_horizon_secs: 86_400,
  workers: 4,
  updated_at: 1_762_000_000,
};

export interface HomeSwitch {
  readonly puts: unknown[];
  /** The server's answer to an address on the home network: refused while the switch is off. */
  readonly answer: (allowed: () => Response) => Response;
}

/** Serves the local-network switch, off at first; `failPuts` writes of it fail before one lands. */
export function serveHomeSwitch({ failPuts = 0 }: { failPuts?: number } = {}): HomeSwitch {
  let row = ROW;
  let failures = failPuts;
  const puts: unknown[] = [];
  server.use(
    http.get("/api/webhooks-settings", () => HttpResponse.json(row)),
    http.put("/api/webhooks-settings", async ({ request }) => {
      const body = (await request.json()) as Partial<WebhooksSettingsView>;
      puts.push(body);
      if (failures > 0) {
        failures -= 1;
        return apiError(500, "internal", "internal server error");
      }
      row = { ...row, ...body };
      return HttpResponse.json(row);
    }),
  );
  return {
    puts,
    answer: (allowed) =>
      row.allow_private ? allowed() : apiError(400, "local_network_refused", GUARD_SENTENCE),
  };
}

/** The switch's row as the button writes it: every other setting as it was. */
export function allowedRow(): Omit<WebhooksSettingsView, "updated_at"> {
  const { updated_at: _updatedAt, ...rest } = ROW;
  return { ...rest, allow_private: true };
}
