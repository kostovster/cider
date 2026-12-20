/** What a session's browser runs on, as its row draws it: a phone, a tablet or a computer. */
export type DeviceKind = "phone" | "tablet" | "computer";

export interface Device {
  readonly name: string;
  readonly kind: DeviceKind;
}

// First match wins: Edge and Opera also send "Chrome/", and Chrome also sends "Safari/".
const BROWSERS: readonly (readonly [RegExp, string])[] = [
  [/\bEdg(?:e|A|iOS)?\//, "Edge"],
  [/\bOPR\//, "Opera"],
  [/\b(?:Firefox|FxiOS)\//, "Firefox"],
  [/\bHeadlessChrome\//, "Headless Chrome"],
  [/\b(?:Chrome|CriOS)\//, "Chrome"],
  [/\bSafari\//, "Safari"],
];

const SYSTEMS: readonly (readonly [RegExp, string, DeviceKind])[] = [
  [/\biPhone\b/, "iPhone", "phone"],
  [/\biPad\b/, "iPad", "tablet"],
  [/\bAndroid\b.*\bMobile\b/, "Android", "phone"],
  [/\bAndroid\b/, "Android", "tablet"],
  [/\bCrOS\b/, "ChromeOS", "computer"],
  [/\bMacintosh\b/, "Mac", "computer"],
  [/\bWindows\b/, "Windows", "computer"],
  [/\bLinux\b/, "Linux", "computer"],
];

const UNKNOWN: Device = { name: "Unknown device", kind: "computer" };

/** A session's device from the `User-Agent` it signed in with: "Safari on iPhone", "Chrome on Linux". */
export function describeDevice(userAgent: string | null | undefined): Device {
  if (!userAgent) {
    return UNKNOWN;
  }
  const browser = BROWSERS.find(([pattern]) => pattern.test(userAgent))?.[1];
  const system = SYSTEMS.find(([pattern]) => pattern.test(userAgent));
  if (system === undefined) {
    return browser === undefined ? UNKNOWN : { name: browser, kind: "computer" };
  }
  const [, os, kind] = system;
  return { name: browser === undefined ? os : `${browser} on ${os}`, kind };
}
