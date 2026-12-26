import { errorMessage } from "@/lib/api";

/** A failed row action's alert under the row's text: the server's message, else `fallback`. */
export function RowError({ error, fallback }: { error: unknown; fallback: string }) {
  return (
    <p role="alert" className="mt-1 text-small wrap-break-word text-status-failed">
      {errorMessage(error, fallback)}
    </p>
  );
}
