// Local-network address heuristic, UI-only: it lists the connections the
// local-network switch affects. The server's egress policy is the enforcement, and
// it alone says when that switch keeps cider from an address; a hostname that
// resolves to a private address but is neither single-label nor on a local suffix
// is not listed.

const LOCAL_SUFFIXES = [".local", ".lan", ".home.arpa", ".internal"];

function isLocalIpv4(host: string): boolean {
  const match = /^(\d+)\.(\d+)\.(\d+)\.(\d+)$/.exec(host);
  if (!match) {
    return false;
  }
  const a = Number(match[1]);
  const b = Number(match[2]);
  return (
    a === 10 ||
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 168) ||
    (a === 169 && b === 254) ||
    (a === 100 && b >= 64 && b <= 127)
  );
}

// `host` is the bracketed, compressed form the URL parser produces, e.g. `[fd00::1]`.
function isLocalIpv6(host: string): boolean {
  const address = host.slice(1, -1);
  const first = Number.parseInt(address.split(":")[0] ?? "", 16);
  if (Number.isNaN(first)) {
    return false;
  }
  return (first & 0xfe00) === 0xfc00 || (first & 0xffc0) === 0xfe80;
}

type LocalReach = "machine" | "network";

function parseUrl(url: string | null): URL | null {
  if (!url) {
    return null;
  }
  try {
    return new URL(url);
  } catch {
    return null;
  }
}

function reachOf(url: URL): LocalReach | null {
  const host = url.hostname.replace(/\.$/, "");
  if (host === "") {
    return null;
  }
  if (host.startsWith("[")) {
    return host === "[::1]" ? "machine" : isLocalIpv6(host) ? "network" : null;
  }
  if (host === "localhost" || host.endsWith(".localhost") || /^127\.\d+\.\d+\.\d+$/.test(host)) {
    return "machine";
  }
  if (isLocalIpv4(host)) {
    return "network";
  }
  return !host.includes(".") || LOCAL_SUFFIXES.some((suffix) => host.endsWith(suffix))
    ? "network"
    : null;
}

/** The host `url` names, and whether it is this machine (loopback, by number or by name). */
export function hostOf(url: string): { readonly host: string; readonly isMachine: boolean } {
  const parsed = parseUrl(url);
  return parsed === null
    ? { host: url, isMachine: false }
    : { host: parsed.hostname, isMachine: reachOf(parsed) === "machine" };
}

type Connection =
  | { readonly kind: "indexer"; readonly name: string; readonly backend: string }
  | { readonly kind: "slskd" | "download-client" | "webhook"; readonly name: string }
  | { readonly kind: "plex" | "jellyfin" | "models" };

/** A configured connection on a local-network address, with its host and port as the URL names them (`localhost:8082`). */
export type LocalConnection = Connection & { readonly address: string; readonly reach: LocalReach };

interface Endpoint {
  readonly name: string;
  readonly url: string;
}

interface Backend extends Endpoint {
  readonly kind: string;
  readonly download_client_id: number | null;
}

interface Client extends Endpoint {
  readonly id: number;
}

/**
 * The connections whose URL is a local-network address, in list order (indexers, download
 * clients, Plex, Jellyfin, the subtitle models, webhooks), an slskd that is a source and a
 * download client once, among the indexers. Loopback (127/8, ::1, `localhost`, `*.localhost`)
 * reaches this `machine`; 10/8, 172.16/12, 192.168/16, 169.254/16, 100.64/10, fc00::/7,
 * fe80::/10, `*.local`, `*.lan`, `*.home.arpa`, `*.internal` and single-label hosts reach the
 * `network`.
 */
export function localNetworkConnections(input: {
  indexers: readonly Backend[];
  downloadClients: readonly Client[];
  plexUrl: string | null;
  jellyfinUrl: string | null;
  modelsUrl: string | null;
  webhooks: readonly Endpoint[];
}): LocalConnection[] {
  const paired = new Set(input.indexers.map((indexer) => indexer.download_client_id));
  const rows: { connection: Connection; url: string | null }[] = [
    ...input.indexers.map(({ name, kind, url, download_client_id }) => ({
      connection:
        download_client_id === null
          ? { kind: "indexer" as const, name, backend: kind }
          : { kind: "slskd" as const, name },
      url,
    })),
    ...input.downloadClients
      .filter((client) => !paired.has(client.id))
      .map(({ name, url }) => ({
        connection: { kind: "download-client" as const, name },
        url,
      })),
    { connection: { kind: "plex" }, url: input.plexUrl },
    { connection: { kind: "jellyfin" }, url: input.jellyfinUrl },
    { connection: { kind: "models" }, url: input.modelsUrl },
    ...input.webhooks.map(({ name, url }) => ({
      connection: { kind: "webhook" as const, name },
      url,
    })),
  ];
  return rows.flatMap(({ connection, url }) => {
    const parsed = parseUrl(url);
    const reach = parsed === null ? null : reachOf(parsed);
    return parsed === null || reach === null
      ? []
      : [{ ...connection, address: parsed.host, reach }];
  });
}
