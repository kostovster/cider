import { describe, expect, it } from "vitest";
import { screen, within } from "@testing-library/react";
import { Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";

import { makeHomeView, makeIdentity, makeUserView } from "@/test/fixtures";
import { stubDesktop } from "@/test/music";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { SECTION_ANCHORS } from "@/routes/admin/settings/sections";
import { SettingsLayout } from "@/routes/admin/settings/SettingsLayout";
import { UsersAccess } from "@/routes/admin/settings/sections/UsersAccess";

function renderAccess() {
  server.use(
    http.get("/api/users", () => HttpResponse.json([makeUserView({ username: "alex" })])),
    http.get("/api/me", () => HttpResponse.json(makeIdentity({ username: "owner" }))),
    http.get("/api/home", () => HttpResponse.json(makeHomeView())),
  );
  return renderWithProviders(
    <Routes>
      <Route path="/admin/settings" element={<SettingsLayout />}>
        <Route path="access" element={<UsersAccess />} />
      </Route>
    </Routes>,
    ["/admin/settings/access"],
  );
}

describe("Access section", () => {
  it("renders each Access anchor as a named group holding its settings", async () => {
    renderAccess();

    const groups = [["users", "Users"]] as const;
    expect(groups.map(([anchor]) => anchor)).toEqual(SECTION_ANCHORS.access);
    for (const [anchor, name] of groups) {
      expect(screen.getByRole("region", { name })).toHaveAttribute("id", anchor);
    }
    const users = screen.getByRole("region", { name: "Users" });
    expect(await within(users).findByText("alex")).toBeInTheDocument();
  });

  it("puts an outline Add user beside the section's name from lg, over Users and its count", async () => {
    stubDesktop();
    renderAccess();

    const heading = await screen.findByRole("heading", { level: 2, name: "Access" });
    const add = await screen.findByRole("button", { name: "Add user" });
    expect(heading.parentElement).toContainElement(add);
    expect(add).toHaveAttribute("data-variant", "outline");
    expect(await screen.findByRole("heading", { name: "Users 1" })).toBeInTheDocument();
    expect(screen.queryByRole("table")).toBeNull();
    expect(await screen.findByRole("list", { name: "Users" })).toBeInTheDocument();
  });

  it("puts a 44 px + in the pushed header below lg, over the rows alone", async () => {
    renderAccess();

    const title = await screen.findByRole("heading", { level: 1, name: "Access" });
    const add = await screen.findByRole("button", { name: "Add user" });
    expect(title.closest("header")).toContainElement(add);
    expect(add).toHaveClass("size-11");
    expect(screen.queryByRole("heading", { level: 2, name: "Users" })).toBeNull();
    expect(await screen.findByRole("list", { name: "Users" })).toBeInTheDocument();
  });

  it("has no filled button on the page", async () => {
    stubDesktop();
    renderAccess();
    await screen.findByText("alex");

    const filled = screen
      .getAllByRole("button")
      .filter((button) => button.getAttribute("data-variant") === "default");
    expect(filled).toEqual([]);
  });
});
