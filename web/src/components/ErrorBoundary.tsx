import { Component, type ErrorInfo, type ReactNode } from "react";
import { AlertTriangle } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";

type ErrorBoundaryProps = {
  children: ReactNode;
};

type ErrorBoundaryState = {
  hasError: boolean;
};

export class ErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  override state: ErrorBoundaryState = { hasError: false };

  static getDerivedStateFromError(): ErrorBoundaryState {
    return { hasError: true };
  }

  override componentDidCatch(error: Error, info: ErrorInfo): void {
    console.error("Unhandled render error", error, info.componentStack);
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

    return (
      <div className="flex min-h-screen items-center justify-center p-6">
        <Card role="alert" className="max-w-md text-center">
          <CardHeader className="items-center gap-3">
            <AlertTriangle className="size-8 text-destructive" aria-hidden="true" />
            <CardTitle>Something went wrong</CardTitle>
            <CardDescription>
              An unexpected error stopped this page from rendering. Reloading usually clears it.
            </CardDescription>
          </CardHeader>
          <CardContent className="flex justify-center">
            <Button onClick={this.handleReload}>Reload</Button>
          </CardContent>
        </Card>
      </div>
    );
  }
}
