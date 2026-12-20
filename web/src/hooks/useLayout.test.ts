import { afterEach, describe, expect, it, vi } from "vitest";
import { renderHook } from "@testing-library/react";

import { useLayout } from "@/hooks/useLayout";
import { stubWidth } from "@/test/music";

describe("useLayout", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("is the sidebar layout from lg and the phone layout below it", () => {
    stubWidth(1024);
    expect(renderHook(() => useLayout()).result.current).toBe("desktop");
    stubWidth(1023);
    expect(renderHook(() => useLayout()).result.current).toBe("phone");
  });
});
