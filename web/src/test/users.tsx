import { screen } from "@testing-library/react";
import type { UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Route, Routes } from "react-router";
import { Toaster } from "sonner";

import type { UserView } from "@/lib/api";
import { SettingsLayout } from "@/routes/admin/settings/SettingsLayout";
import { UsersAccess } from "@/routes/admin/settings/sections/UsersAccess";
import { DirtyProbe } from "@/test/dirty-probe";
import { makeHomeView, makeIdentity } from "@/test/fixtures";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";

export function renderUsers() {
  server.use(http.get("/api/home", () => HttpResponse.json(makeHomeView())));
  return renderWithProviders(
    <>
      <Routes>
        <Route path="/admin/settings" element={<SettingsLayout />}>
          <Route path="access" element={<UsersAccess />} />
        </Route>
      </Routes>
      <Toaster />
      <DirtyProbe />
    </>,
    ["/admin/settings/access"],
  );
}

export function serveUsers(users: UserView[]) {
  server.use(http.get("/api/users", () => HttpResponse.json(users)));
}

export function serveMe(id = 1) {
  server.use(
    http.get("/api/me", () => HttpResponse.json(makeIdentity({ id, username: "operator" }))),
  );
}

export async function rowFor(username: string): Promise<HTMLElement> {
  const row = (await screen.findByText(username)).closest('[data-testid="user-row"]');
  if (!(row instanceof HTMLElement)) {
    throw new Error(`expected a user row for ${username}`);
  }
  return row;
}

export async function openPane(user: UserEvent, username: string): Promise<HTMLElement> {
  await user.click(await screen.findByRole("button", { name: `Edit ${username}` }));
  return screen.getByRole("group", { name: `Edit ${username}` });
}

export function held(): { gate: Promise<void>; release: () => void } {
  let release!: () => void;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  return { gate, release };
}
