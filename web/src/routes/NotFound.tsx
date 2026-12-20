/**
 * The catch-all views for URLs no route matches.
 *
 * The backend serves `index.html` for any unknown non-API path so deep links
 * work, which means an unmatched URL reaches the router rather than a server
 * 404. Without a catch-all, `<Routes>` renders nothing and the user is left
 * staring at a blank page.
 *
 * The top-level view deliberately does not redirect to `/admin`: a household
 * member who mistypes a portal link would be bounced into an operator login
 * they cannot use. It names both surfaces and lets the reader pick.
 */
import { Compass } from "lucide-react";
import { Link } from "react-router";

import { EmptyState } from "@/components/primitives/empty-state";
import { Button } from "@/components/ui/button";

/** Unmatched URL outside either shell — offers both entry points. */
export function NotFound() {
  return (
    <main className="flex min-h-svh items-center justify-center p-6">
      <EmptyState
        className="max-w-md"
        icon={Compass}
        title="Page not found"
        description="That address does not match anything in cider. It may have moved, or the link may be incomplete."
        action={
          <div className="flex flex-wrap justify-center gap-2">
            <Button asChild>
              <Link to="/admin">Go to Home</Link>
            </Button>
            <Button asChild variant="outline">
              <Link to="/request">Request a title</Link>
            </Button>
          </div>
        }
      />
    </main>
  );
}

/** Unmatched URL inside the request portal — stays within the portal. */
export function RequestNotFound() {
  return (
    <div className="mx-auto max-w-md p-6">
      <EmptyState
        icon={Compass}
        title="Page not found"
        description="That address does not match anything in the request portal."
        action={
          <Button asChild>
            <Link to="/request/browse">Browse titles</Link>
          </Button>
        }
      />
    </div>
  );
}
