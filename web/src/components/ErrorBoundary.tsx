import { Component, type ErrorInfo, type ReactNode } from "react";
import { AlertTriangle } from "lucide-react";

import { WRAPPING_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { ADMIN_HOME, PORTAL_HOME, PORTAL_ROOT } from "@/lib/pages";
import { reloadIfRestarted } from "@/lib/restart";

type ErrorBoundaryProps = {
  children: ReactNode;
};

type ErrorBoundaryState = {
  hasError: boolean;
};

function startPage(pathname: string): { name: string; path: string } {
  return pathname.startsWith(PORTAL_ROOT)
    ? { name: "Browse", path: PORTAL_HOME }
    : { name: "Home", path: ADMIN_HOME };
}

export class ErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  override state: ErrorBoundaryState = { hasError: false };

  static getDerivedStateFromError(): ErrorBoundaryState {
    return { hasError: true };
  }

  override componentDidCatch(error: Error, info: ErrorInfo): void {
    console.error("Unhandled render error", error, info.componentStack);
    // Safe to leave: it never rejects, and without a reload the page below stands.
    void reloadIfRestarted();
  }

  // A re-render repeats a failure that lives in the loaded page (a chunk a deploy
  // replaced), so Reload loads the page again.
  handleReload = (): void => {
    window.location.reload();
  };

  override render(): ReactNode {
    if (!this.state.hasError) {
      return this.props.children;
    }

    const start = startPage(window.location.pathname);
    return (
      <div className="flex min-h-screen items-center justify-center p-6">
        <Card role="alert" className="w-full max-w-md text-center">
          <CardHeader className="justify-items-center gap-3">
            <AlertTriangle className="size-8 text-destructive" aria-hidden="true" />
            <CardTitle>This page stopped working.</CardTitle>
          </CardHeader>
          <CardContent className="flex flex-wrap justify-center gap-2">
            <Button className={WRAPPING_ACTION} onClick={this.handleReload}>
              Reload
            </Button>
            <Button
              variant="outline"
              className={WRAPPING_ACTION}
              onClick={() => window.location.assign(start.path)}
            >
              Go to {start.name}
            </Button>
          </CardContent>
        </Card>
      </div>
    );
  }
}
