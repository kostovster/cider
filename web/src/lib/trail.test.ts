import { describe, expect, it } from "vitest";
import { NavigationType } from "react-router";

import { previousPath, startTrail, walk, type Trail } from "@/lib/trail";

const LIST = { key: "list", pathname: "/admin/movies", search: "", hash: "" };
const TITLE = { key: "title", pathname: "/admin/movies/7", search: "?file=3", hash: "#history" };
const HOME = { key: "home", pathname: "/admin", search: "", hash: "" };

const LEFT_LIST = { path: "/admin/movies", address: "/admin/movies" };
const LEFT_TITLE = { path: "/admin/movies/7", address: "/admin/movies/7?file=3#history" };

const { Push, Replace, Pop } = NavigationType;

function listThenTitle(): Trail {
  return walk(startTrail(LIST), { action: Push, place: TITLE });
}

describe("the trail", () => {
  it("starts with the loaded page and nothing before it", () => {
    const trail = startTrail(LIST);
    expect(trail.arrival).toEqual({ how: "load", left: null });
    expect(previousPath(trail)).toBeNull();
  });

  it("stays the same trail while the router stays where it is", () => {
    const trail = listThenTitle();
    expect(walk(trail, { action: Push, place: TITLE })).toBe(trail);
  });

  it("puts an opened page after the one it was opened from", () => {
    const trail = listThenTitle();
    expect(previousPath(trail)).toBe("/admin/movies");
    expect(trail.arrival).toEqual({ how: "forward", left: LEFT_LIST });
  });

  it("keeps what came before when a page rewrites its own address", () => {
    const opened = listThenTitle();
    const rewritten = walk(opened, {
      action: Replace,
      place: { ...TITLE, key: "title-2", search: "?file=9" },
    });
    expect(previousPath(rewritten)).toBe("/admin/movies");
    expect(rewritten.arrival).toBe(opened.arrival);
  });

  it("names a left page by the address it was opened by, whatever it wrote there since", () => {
    const rewritten = walk(listThenTitle(), {
      action: Replace,
      place: { ...TITLE, key: "title-2", search: "?file=9" },
    });
    expect(walk(rewritten, { action: Pop, place: LIST }).arrival.left).toEqual(LEFT_TITLE);
  });

  it("takes the page a redirect leads to in the place of the one that redirects", () => {
    const redirected = walk(listThenTitle(), { action: Replace, place: HOME });
    expect(previousPath(redirected)).toBe("/admin/movies");
    expect(redirected.arrival).toEqual({ how: "forward", left: LEFT_TITLE });
  });

  it("goes back to the step and says which page was left", () => {
    const back = walk(listThenTitle(), { action: Pop, place: LIST });
    expect(previousPath(back)).toBeNull();
    expect(back.arrival).toEqual({ how: "history", left: LEFT_TITLE });
  });

  it("goes forward again after going back", () => {
    const forward = walk(walk(listThenTitle(), { action: Pop, place: LIST }), {
      action: Pop,
      place: TITLE,
    });
    expect(previousPath(forward)).toBe("/admin/movies");
    expect(forward.arrival).toEqual({ how: "history", left: LEFT_LIST });
  });

  it("forgets the pages ahead once another page is opened", () => {
    const elsewhere = walk(walk(listThenTitle(), { action: Pop, place: LIST }), {
      action: Push,
      place: HOME,
    });
    expect(elsewhere.steps.map(({ key }) => key)).toEqual(["list", "home"]);
  });

  it("starts anew at an entry it does not know, as after a reload", () => {
    const back = walk(startTrail(TITLE), { action: Pop, place: LIST });
    expect(back.steps.map(({ key }) => key)).toEqual(["list"]);
    expect(previousPath(back)).toBeNull();
    expect(back.arrival).toEqual({ how: "load", left: LEFT_TITLE });
  });

  it("leaves no page when only the query or the anchor changed", () => {
    const moved = walk(startTrail(LIST), {
      action: Push,
      place: { ...LIST, key: "lens", search: "?lens=missing" },
    });
    expect(moved.arrival).toEqual({ how: "forward", left: null });
  });
});
