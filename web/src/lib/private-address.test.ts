import { describe, expect, it } from "vitest";

import { hostOf, localNetworkConnections } from "@/lib/private-address";

describe("hostOf", () => {
  it.each([
    ["http://192.168.1.20:8080", { host: "192.168.1.20", isMachine: false }],
    ["http://qbittorrent:8080/", { host: "qbittorrent", isMachine: false }],
    ["http://localhost:8080", { host: "localhost", isMachine: true }],
    ["http://127.0.0.1:8080", { host: "127.0.0.1", isMachine: true }],
    ["http://[::1]:8080", { host: "[::1]", isMachine: true }],
  ])("names the host of %s, and whether it is this machine", (url, expected) => {
    expect(hostOf(url)).toEqual(expected);
  });
});

function reachOf(url: string | null): string | null {
  const [connection] = localNetworkConnections({
    indexers: [],
    downloadClients: [],
    plexUrl: url,
    jellyfinUrl: null,
    modelsUrl: null,
    webhooks: [],
  });
  return connection?.reach ?? null;
}

describe("the reach of a connection's URL", () => {
  it.each([
    ["http://9.255.255.255", null],
    ["http://10.0.0.1:9696", "network"],
    ["http://10.255.255.255", "network"],
    ["http://11.0.0.1", null],
    ["http://172.16.0.1", "network"],
    ["http://172.31.255.255", "network"],
    ["http://172.15.255.255", null],
    ["http://172.32.0.1", null],
    ["http://192.167.255.255", null],
    ["http://192.168.1.20:8080/api", "network"],
    ["http://192.168.255.255", "network"],
    ["http://192.169.0.1", null],
    ["http://126.255.255.255", null],
    ["http://127.0.0.1:32400", "machine"],
    ["http://127.255.255.255", "machine"],
    ["http://128.0.0.1", null],
    ["http://169.253.255.255", null],
    ["http://169.254.169.254", "network"],
    ["http://169.255.0.1", null],
    ["http://100.64.0.1", "network"],
    ["http://100.127.255.255", "network"],
    ["http://100.63.255.255", null],
    ["http://100.128.0.1", null],
    ["https://8.8.8.8", null],
  ])("IPv4 %s → %s", (url, expected) => {
    expect(reachOf(url)).toBe(expected);
  });

  it.each([
    ["http://[::1]:8080", "machine"],
    ["http://[fc00::1]", "network"],
    ["http://[fd12:3456::1]", "network"],
    ["http://[fe80::1]", "network"],
    ["http://[febf::1]", "network"],
    ["http://[fec0::1]", null],
    ["http://[fbff::1]", null],
    ["http://[2001:db8::1]", null],
    ["http://[::]", null],
  ])("IPv6 %s → %s", (url, expected) => {
    expect(reachOf(url)).toBe(expected);
  });

  it.each([
    ["http://localhost:9696", "machine"],
    ["http://sonarr.localhost", "machine"],
    ["http://NAS.local:8080", "network"],
    ["http://box.lan", "network"],
    ["http://plex.home.arpa:32400", "network"],
    ["http://svc.internal", "network"],
    ["http://nas.local.", "network"],
    ["http://qbittorrent:8080", "network"],
    ["https://tracker.example.com", null],
    ["https://local.example.com", null],
    ["https://example.lan.com", null],
  ])("hostname %s → %s", (url, expected) => {
    expect(reachOf(url)).toBe(expected);
  });

  it.each([null, "", "not a url", "192.168.1.5:8080", "http://", "file:///srv/x"])(
    "unparseable or hostless %s → null",
    (url) => {
      expect(reachOf(url)).toBeNull();
    },
  );
});

describe("localNetworkConnections", () => {
  it("lists each local connection in list order with its address and reach", () => {
    expect(
      localNetworkConnections({
        indexers: [
          {
            name: "Prowlarr",
            kind: "torznab",
            url: "http://prowlarr:9696/api",
            download_client_id: null,
          },
          {
            name: "The Pirate Bay",
            kind: "the_pirate_bay",
            url: "https://tracker.example.com",
            download_client_id: null,
          },
          {
            name: "slskd",
            kind: "soulseek",
            url: "http://127.0.0.1:5030",
            download_client_id: 2,
          },
          {
            name: "second slskd",
            kind: "soulseek",
            url: "http://10.0.0.9:5030",
            download_client_id: null,
          },
        ],
        downloadClients: [
          { id: 1, name: "qBittorrent", url: "http://localhost:8082" },
          { id: 2, name: "slskd", url: "http://127.0.0.1:5030" },
          { id: 3, name: "third slskd", url: "http://127.0.0.1:5031" },
        ],
        plexUrl: "http://127.0.0.1:32400",
        jellyfinUrl: "https://jellyfin.example.com",
        modelsUrl: "http://192.168.1.10:8086/v1",
        webhooks: [{ name: "enhance-album", url: "http://10.0.4.80:7982/hook" }],
      }),
    ).toEqual([
      {
        kind: "indexer",
        name: "Prowlarr",
        backend: "torznab",
        address: "prowlarr:9696",
        reach: "network",
      },
      { kind: "slskd", name: "slskd", address: "127.0.0.1:5030", reach: "machine" },
      {
        kind: "indexer",
        name: "second slskd",
        backend: "soulseek",
        address: "10.0.0.9:5030",
        reach: "network",
      },
      {
        kind: "download-client",
        name: "qBittorrent",
        address: "localhost:8082",
        reach: "machine",
      },
      {
        kind: "download-client",
        name: "third slskd",
        address: "127.0.0.1:5031",
        reach: "machine",
      },
      { kind: "plex", address: "127.0.0.1:32400", reach: "machine" },
      { kind: "models", address: "192.168.1.10:8086", reach: "network" },
      { kind: "webhook", name: "enhance-album", address: "10.0.4.80:7982", reach: "network" },
    ]);
  });

  it("lists a local Jellyfin and nothing for an unset Plex", () => {
    expect(
      localNetworkConnections({
        indexers: [],
        downloadClients: [],
        plexUrl: null,
        jellyfinUrl: "http://nas.local:8096/jellyfin",
        modelsUrl: null,
        webhooks: [],
      }),
    ).toEqual([{ kind: "jellyfin", address: "nas.local:8096", reach: "network" }]);
  });

  it("is empty when nothing looks local", () => {
    expect(
      localNetworkConnections({
        indexers: [
          {
            name: "Internet Archive",
            kind: "internet_archive",
            url: "https://archive.example",
            download_client_id: null,
          },
        ],
        downloadClients: [],
        plexUrl: null,
        jellyfinUrl: null,
        modelsUrl: "https://models.example.com/v1",
        webhooks: [{ name: "notify", url: "https://hooks.example.com/cider" }],
      }),
    ).toEqual([]);
  });
});
