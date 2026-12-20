/**
 * Connection-editor schemas + adapters. The non-UI
 * half of the connection editors: the per-kind constants, rhf+zod form schemas,
 * and the wire-payload adapters (form values → create/update bodies) for the two
 * Connections kinds — Indexers and Download clients. Kept apart from the editor
 * JSX so the form logic is unit-readable and the editor files stay a composition
 * of UI.
 */
import { z } from "zod";

import type { AuthInput, AuthUpdate, DownloadClientView, IndexerView } from "@/lib/api";

export const INDEXER_KINDS = [
  { value: "newznab", label: "Usenet (Newznab)" },
  { value: "torznab", label: "Torrent (Torznab)" },
  { value: "the_pirate_bay", label: "The Pirate Bay" },
  { value: "internet_archive", label: "Internet Archive" },
  { value: "rutracker", label: "RuTracker" },
  { value: "soulseek", label: "Soulseek (slskd)" },
];

export type IndexerAuthKind = AuthInput["kind"];

export const INDEXER_AUTH_KINDS: { value: IndexerAuthKind; label: string }[] = [
  { value: "none", label: "None" },
  { value: "api_key", label: "API key" },
  { value: "session_cookie", label: "Session cookie" },
  { value: "form_login", label: "Username and password" },
  { value: "captcha_gated_cookie", label: "Captcha-gated cookie" },
];

/** Narrow an arbitrary wire string to a known indexer auth kind. */
export function toIndexerAuthKind(value: string | undefined): IndexerAuthKind {
  return INDEXER_AUTH_KINDS.find((k) => k.value === value)?.value ?? "none";
}

export const DOWNLOAD_CLIENT_KIND_VALUES = [
  "qbittorrent",
  "sabnzbd",
  "nzbget",
  "soulseek",
] as const;

export type DownloadClientKind = (typeof DOWNLOAD_CLIENT_KIND_VALUES)[number];

export type DownloadClientAuthKind = "subnet" | "password" | "api_key";

/** What the download-client editor asks for, for one client kind. */
export interface DownloadClientForm {
  label: string;
  /** Where a new client's credential is found, or `null` when the type says enough. */
  hint: string | null;
  urlPlaceholder: string;
  /** The auth modes the kind takes; a new client starts on the first, and more than one shows the Sign-in select. */
  auth: readonly [DownloadClientAuthKind, ...DownloadClientAuthKind[]];
  /** The downloads-directory hint, or `null` for a kind that takes no downloads directory. */
  downloadsDir: string | null;
}

export const DOWNLOAD_CLIENT_FORMS: Record<DownloadClientKind, DownloadClientForm> = {
  qbittorrent: {
    label: "qBittorrent",
    hint: null,
    urlPlaceholder: "http://127.0.0.1:8080",
    auth: ["subnet", "password"],
    downloadsDir: null,
  },
  sabnzbd: {
    label: "SABnzbd",
    hint: "Copy its API key from Config → General in SABnzbd.",
    urlPlaceholder: "http://127.0.0.1:8080",
    auth: ["api_key"],
    downloadsDir: null,
  },
  nzbget: {
    label: "NZBGet",
    hint: "Sign in with the control or restricted user from Settings → Security in NZBGet.",
    urlPlaceholder: "http://127.0.0.1:6789",
    auth: ["password"],
    downloadsDir: null,
  },
  soulseek: {
    label: "Soulseek (slskd)",
    hint: null,
    urlPlaceholder: "http://127.0.0.1:5030",
    auth: ["api_key"],
    downloadsDir: "Where slskd puts finished downloads.",
  },
};

/** Narrow a stored kind string to a download-client kind. */
export function toDownloadClientKind(value: string | undefined): DownloadClientKind {
  return DOWNLOAD_CLIENT_KIND_VALUES.find((kind) => kind === value) ?? "qbittorrent";
}

function toDownloadClientAuthKind(value: string | undefined): DownloadClientAuthKind {
  return value === "password" || value === "api_key" ? value : "subnet";
}

export const indexerFormSchema = z
  .object({
    name: z.string().min(1, "Required"),
    kind: z.string().min(1, "Required"),
    url: z.url("Must be a valid URL"),
    priority: z.string().regex(/^\d+$/, "Whole number"),
    categories: z.array(z.string()),
    editing: z.boolean(),
    authKind: z.enum(["none", "api_key", "session_cookie", "form_login", "captcha_gated_cookie"]),
    // The stored auth kind (empty on create). Used to detect a kind change on
    // edit so the new kind's secret is validated like create.
    currentAuthKind: z.string(),
    key: z.string(),
    cookie: z.string(),
    username: z.string(),
    password: z.string(),
  })
  .superRefine((values, ctx) => {
    // Soulseek authenticates only by slskd API key: reject any other
    // auth for the kind. One-directional — api_key stays valid for the Usenet /
    // torrent kinds that legitimately use it.
    if (values.kind === "soulseek" && values.authKind !== "api_key") {
      ctx.addIssue({
        code: "custom",
        message: "Soulseek requires an API key",
        path: ["authKind"],
      });
    }
    // On a same-kind edit, a blank secret means "keep the stored one" — skip
    // required-secret validation. On create OR a kind change, the new kind's
    // secret must be present (a blank would otherwise store an empty secret),
    // so validate it the same way create does.
    const kindChanged = values.authKind !== values.currentAuthKind;
    if (values.editing && !kindChanged) {
      return;
    }
    const require = (field: "key" | "cookie" | "username" | "password") => {
      if (!values[field].trim()) {
        ctx.addIssue({ code: "custom", message: "Required", path: [field] });
      }
    };
    switch (values.authKind) {
      case "api_key":
        require("key");
        break;
      case "session_cookie":
      case "captcha_gated_cookie":
        require("cookie");
        break;
      case "form_login":
        require("username");
        require("password");
        break;
      case "none":
        break;
    }
  });

export type IndexerFormValues = z.infer<typeof indexerFormSchema>;

export const downloadClientFormSchema = z
  .object({
    kind: z.enum(DOWNLOAD_CLIENT_KIND_VALUES),
    name: z.string().min(1, "Required"),
    url: z.url("Must be a valid URL"),
    auth_kind: z.enum(["subnet", "password", "api_key"]),
    // The stored auth kind (empty on create). A blank secret keeps the stored
    // one only while the auth kind is unchanged; otherwise it is required.
    stored_auth_kind: z.string(),
    username: z.string(),
    password: z.string(),
    downloads_dir: z.string(),
    path_mappings: z.array(
      z.object({
        remote: z.string().trim().min(1, "Required"),
        local: z.string().trim().min(1, "Required"),
      }),
    ),
  })
  .superRefine((values, ctx) => {
    const required = (field: "username" | "password" | "downloads_dir") => {
      if (!values[field].trim()) {
        ctx.addIssue({ code: "custom", message: "Required", path: [field] });
      }
    };
    // Soulseek reconstructs content_path from the downloads directory, so it is
    // required for the kind (the backend rejects a blank one too).
    if (DOWNLOAD_CLIENT_FORMS[values.kind].downloadsDir !== null) {
      required("downloads_dir");
    }
    if (values.auth_kind === "password") {
      required("username");
    }
    if (values.auth_kind !== "subnet" && values.auth_kind !== values.stored_auth_kind) {
      required("password");
    }
  });

export type DownloadClientFormValues = z.infer<typeof downloadClientFormSchema>;

export function toIndexerAuthInput(values: IndexerFormValues): AuthInput {
  switch (values.authKind) {
    case "none":
      return { kind: "none" };
    case "api_key":
      return { kind: "api_key", key: values.key.trim() };
    case "session_cookie":
      return { kind: "session_cookie", cookie: values.cookie.trim() };
    case "form_login":
      return {
        kind: "form_login",
        username: values.username.trim(),
        password: values.password,
      };
    case "captcha_gated_cookie":
      return { kind: "captcha_gated_cookie", cookie: values.cookie.trim() };
  }
}

/**
 * Build the `auth` field for an indexer EDIT — `undefined` means "send no auth,
 * keep the stored credential untouched".
 *
 * When the kind is unchanged, only TOUCHED credential fields are sent: for
 * `form_login` the backend merges per field (an omitted username/password keeps
 * the stored value), so changing only the password never wipes the username and
 * vice versa; for the single-secret kinds a blank field is omitted entirely. A
 * kind CHANGE is a full replace, where the new credential's fields are required.
 */
export function buildAuthUpdate(
  values: IndexerFormValues,
  currentAuthKind: string,
): AuthUpdate | undefined {
  const kindChanged = values.authKind !== currentAuthKind;
  switch (values.authKind) {
    case "none":
      return kindChanged ? { kind: "none" } : undefined;
    case "api_key": {
      const key = values.key.trim();
      if (kindChanged) {
        return { kind: "api_key", key };
      }
      return key ? { kind: "api_key", key } : undefined;
    }
    case "session_cookie": {
      const cookie = values.cookie.trim();
      if (kindChanged) {
        return { kind: "session_cookie", cookie };
      }
      return cookie ? { kind: "session_cookie", cookie } : undefined;
    }
    case "captcha_gated_cookie": {
      const cookie = values.cookie.trim();
      if (kindChanged) {
        return { kind: "captcha_gated_cookie", cookie };
      }
      return cookie ? { kind: "captcha_gated_cookie", cookie } : undefined;
    }
    case "form_login": {
      const username = values.username.trim();
      const password = values.password;
      if (kindChanged) {
        // Full replace — both fields required on a kind change (the form
        // validates them in create mode; the user just switched to form_login).
        return { kind: "form_login", username, password };
      }
      // Same kind: per-field merge. Send only the fields the operator touched
      // so an untouched field keeps its stored value.
      if (!username && !password) {
        return undefined;
      }
      return {
        kind: "form_login",
        ...(username ? { username } : {}),
        ...(password ? { password } : {}),
      };
    }
  }
}

export function indexerDefaults(value?: IndexerView): IndexerFormValues {
  return {
    name: value?.name ?? "",
    kind: value?.kind ?? "",
    url: value?.url ?? "",
    priority: String(value?.priority ?? 1),
    categories: value?.categories ?? [],
    editing: value !== undefined,
    authKind: toIndexerAuthKind(value?.auth_kind),
    currentAuthKind: value ? toIndexerAuthKind(value.auth_kind) : "",
    key: "",
    cookie: "",
    username: "",
    password: "",
  };
}

/** Form values for a stored client, or a new client of the given kind (qBittorrent when none). */
export function downloadClientDefaults(
  from: DownloadClientView | DownloadClientKind | undefined,
): DownloadClientFormValues {
  const value = typeof from === "object" ? from : undefined;
  const kind = typeof from === "string" ? from : toDownloadClientKind(value?.kind);
  const storedAuthKind = value ? toDownloadClientAuthKind(value.auth_kind) : undefined;
  return {
    kind,
    name: value?.name ?? "",
    url: value?.url ?? "",
    auth_kind: storedAuthKind ?? DOWNLOAD_CLIENT_FORMS[kind].auth[0],
    stored_auth_kind: storedAuthKind ?? "",
    username: value?.username ?? "",
    password: "",
    downloads_dir: value?.downloads_dir ?? "",
    path_mappings: value?.path_mappings ?? [],
  };
}
