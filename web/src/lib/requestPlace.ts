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
    default:
      return "on_the_way";
  }
}

/**
 * Where a request stands: on the way while nothing it asked for can be watched and something
 * may still come, in the library once something can, earlier once that is gone.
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
