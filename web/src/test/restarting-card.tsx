import type { ReactElement } from "react";
import type { RenderResult } from "@testing-library/react";
import { Toaster } from "sonner";

import { RestartBanner, RestartWaitProvider } from "@/components/blocks/restart-banner";
import { DirtyIds } from "@/test/dirty-probe";
import { renderWithProviders } from "@/test/render";

/** Renders a card whose save restarts cider under the restart wait and its banner, beside a toaster and the "Dirty sources" output. */
export function renderRestartingCard(card: ReactElement): RenderResult {
  return renderWithProviders(
    <RestartWaitProvider>
      <RestartBanner />
      {card}
      <DirtyIds />
      <Toaster />
    </RestartWaitProvider>,
  );
}
