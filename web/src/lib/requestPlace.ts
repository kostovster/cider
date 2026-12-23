import type { RequestView } from "@/lib/requestApi";
import { unreachable } from "@/lib/utils";

/** The part of My requests a request stands in. */
export type RequestPlace = "on_the_way" | "in_library" | "earlier" | "declined";

function completedPlace(progress: RequestView["progress"]): RequestPlace {
  switch (progress?.kind) {
    case undefined:
    case "available":
      return "in_library";
    case "episodes":
      return progress.ready > 0 ? "in_library" : "on_the_way";
    case "gone":
      return "earlier";
    case "downloading":
    case "waiting_for_release":
    case "in_cinemas":
    case "searching":
    case "waiting_to_air":
      return "on_the_way";
    default:
      return unreachable(progress, "Unhandled request progress");
  }
}

/**
 * Where a request stands. A pending or approved one is on the way, whatever of it is ready; a
 * completed one is in the library once something of it can be watched, on the way before that,
 * and earlier once it is gone.
 */
export function requestPlace({
  status,
  progress,
}: Pick<RequestView, "status" | "progress">): RequestPlace {
  switch (status) {
    case "pending":
    case "approved":
      return "on_the_way";
    case "completed":
      return completedPlace(progress);
    case "declined":
      return "declined";
    default:
      return unreachable(status, `Unhandled request status: ${String(status)}`);
  }
}
