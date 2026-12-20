import { describe, expect, it } from "vitest";

import { isHousehold } from "@/lib/accounts";
import { makeUserView } from "@/test/fixtures";

describe("isHousehold", () => {
  it("is a user-role account that is not a service account", () => {
    expect(
      [
        makeUserView({ role: "user" }),
        makeUserView({ role: "admin" }),
        makeUserView({ role: "user", service_account: true }),
        makeUserView({ role: "admin", service_account: true }),
      ].map(isHousehold),
    ).toEqual([true, false, false, false]);
  });
});
