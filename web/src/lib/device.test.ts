import { describe, expect, it } from "vitest";

import { describeDevice } from "@/lib/device";

const SAFARI_IPHONE =
  "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1";
const CHROME_LINUX =
  "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const SAFARI_MAC =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15";
const EDGE_WINDOWS =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";
const FIREFOX_ANDROID = "Mozilla/5.0 (Android 14; Mobile; rv:132.0) Gecko/132.0 Firefox/132.0";
const CHROME_IPAD =
  "Mozilla/5.0 (iPad; CPU OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1";
const HEADLESS_CHROME_LINUX =
  "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/131.0.0.0 Safari/537.36";

describe("describeDevice", () => {
  it.each([
    [SAFARI_IPHONE, "Safari on iPhone", "phone"],
    [CHROME_LINUX, "Chrome on Linux", "computer"],
    [SAFARI_MAC, "Safari on Mac", "computer"],
    [EDGE_WINDOWS, "Edge on Windows", "computer"],
    [FIREFOX_ANDROID, "Firefox on Android", "phone"],
    [CHROME_IPAD, "Chrome on iPad", "tablet"],
    [HEADLESS_CHROME_LINUX, "Headless Chrome on Linux", "computer"],
  ])("names %s", (userAgent, name, kind) => {
    expect(describeDevice(userAgent)).toEqual({ name, kind });
  });

  it("names the system alone when the browser is unknown", () => {
    expect(describeDevice("SomeApp/2.0 (Linux)")).toEqual({ name: "Linux", kind: "computer" });
  });

  it("names the browser alone when the system is unknown", () => {
    expect(describeDevice("Firefox/132.0")).toEqual({ name: "Firefox", kind: "computer" });
  });

  it.each([null, undefined, "", "curl/8.5.0"])("reads %j as an unknown device", (userAgent) => {
    expect(describeDevice(userAgent)).toEqual({ name: "Unknown device", kind: "computer" });
  });
});
