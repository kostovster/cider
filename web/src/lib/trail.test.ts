import { describe, expect, it } from "vitest";
import { NavigationType } from "react-router";

import { previousPath, startTrail, walk, type Trail } from "@/lib/trail";

const LIST = { key: "list", pathname: "/admin/movies" };
const TITLE = { key: "title", pathname: "/admin/movies/7" };
const HOME = { key: "home", pathname: "/admin" };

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
    expect(trail.arrival).toEqual({ how: "forward", left: "/admin/movies" });
  });

  it("keeps what came before when a page rewrites its own address", () => {
    const opened = listThenTitle();
    const rewritten = walk(opened, {
      action: Replace,
      place: { key: "title-2", pathname: TITLE.pathname },
    });
    expect(previousPath(rewritten)).toBe("/admin/movies");
    expect(rewritten.arrival).toBe(opened.arrival);
  });

  it("takes the page a redirect leads to in the place of the one that redirects", () => {
    const redirected = walk(listThenTitle(), { action: Replace, place: HOME });
    expect(previousPath(redirected)).toBe("/admin/movies");
    expect(redirected.arrival).toEqual({ how: "forward", left: "/admin/movies/7" });
  });

  it("goes back to the step and says which page was left", () => {
    const back = walk(listThenTitle(), { action: Pop, place: LIST });
    expect(previousPath(back)).toBeNull();
    expect(back.arrival).toEqual({ how: "history", left: "/admin/movies/7" });
  });

  it("goes forward again after going back", () => {
    const forward = walk(walk(listThenTitle(), { action: Pop, place: LIST }), {
      action: Pop,
      place: TITLE,
    });
    expect(previousPath(forward)).toBe("/admin/movies");
    expect(forward.arrival).toEqual({ how: "history", left: "/admin/movies" });
  });

  it("forgets the pages ahead once another page is opened", () => {
    const elsewhere = walk(walk(listThenTitle(), { action: Pop, place: LIST }), {
      action: Push,
      place: HOME,
    });
    expect(elsewhere.steps).toEqual([LIST, HOME]);
  });

  it("starts anew at an entry it does not know, as after a reload", () => {
    const back = walk(startTrail(TITLE), { action: Pop, place: LIST });
    expect(back.steps).toEqual([LIST]);
    expect(previousPath(back)).toBeNull();
    expect(back.arrival).toEqual({ how: "load", left: "/admin/movies/7" });
  });

  it("leaves no page when only the query or the anchor changed", () => {
    const moved = walk(startTrail(LIST), {
      action: Push,
      place: { key: "lens", pathname: LIST.pathname },
    });
    expect(moved.arrival).toEqual({ how: "forward", left: null });
  });
});
