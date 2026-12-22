import { errorMessage, isLocalNetworkRefusal, type ProbeResult as ProbeAnswer } from "@/lib/api";
import { unreachable } from "@/lib/utils";

/**
 * A `/test` answer in plain words: a pass, or a probe that did not pass, each
 * with a plain-language message.
 */
export type ProbeResult =
  | { readonly ok: true; readonly message: string; readonly detail?: string }
  | {
      readonly ok: false;
      /**
       * `slowed` when the site asked cider to slow down, no failure; `home-network` when only the
       * local-network switch keeps cider from the address; absent for any other failure.
       */
      readonly cause?: "slowed" | "home-network";
      readonly message: string;
      readonly detail?: string;
    };

const CONNECTION_FAILED = "Connection failed.";

/** The verdict of a write or probe refused because the address is on the home network. */
export function refusedAtHome(error: unknown): ProbeResult {
  return {
    ok: false,
    cause: "home-network",
    message: CONNECTION_FAILED,
    detail: errorMessage(error, CONNECTION_FAILED),
  };
}

/** Whether `result` failed only for the local-network switch, which the operator may turn on. */
export function asksForHome(result: ProbeResult | null | undefined): boolean {
  return result?.ok === false && result.cause === "home-network";
}

export function normalizeProbe(answer: ProbeAnswer): ProbeResult {
  const detail = answer.detail ?? undefined;
  const withDetail = <T extends ProbeResult>(result: T): T =>
    detail ? { ...result, detail } : result;

  switch (answer.status) {
    case "healthy":
      return withDetail({ ok: true, message: "Connection healthy." });
    case "rate_limited":
      return withDetail({ ok: false, cause: "slowed", message: "Slowed down by the site." });
    case "local_network_refused":
      return withDetail({ ok: false, cause: "home-network", message: CONNECTION_FAILED });
    case "unhealthy":
      return withDetail({ ok: false, message: CONNECTION_FAILED });
    default:
      return unreachable(answer.status, `Unhandled probe status: ${JSON.stringify(answer.status)}`);
  }
}

/** Runs a `/test` probe; a request that got no verdict reads as a failed probe with its reason. */
export async function runProbe(probe: () => Promise<ProbeAnswer>): Promise<ProbeResult> {
  try {
    return normalizeProbe(await probe());
  } catch (err) {
    if (isLocalNetworkRefusal(err)) {
      return refusedAtHome(err);
    }
    return {
      ok: false,
      message: "Test failed.",
      detail: errorMessage(err, "The test could not reach cider."),
    };
  }
}
