import net from "node:net";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { startPgUnixRelay } from "../scripts/pg-unix-relay.mjs";

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn();
});

function echoServer(unixSocket: string): Promise<net.Server> {
  const server = net.createServer((c) => {
    c.on("data", (chunk) =>
      c.write(Buffer.from(String(chunk.toString()).toUpperCase())),
    );
    c.on("error", () => {});
  });
  return new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(unixSocket, () => resolve(server));
  });
}

function roundtrip(port: number, payload: string): Promise<string> {
  return new Promise((resolve, reject) => {
    const s = net.connect({ host: "127.0.0.1", port }, () => s.write(payload));
    let buf = "";
    s.on("data", (d) => {
      buf += d.toString();
    });
    s.on("close", () => resolve(buf));
    s.on("error", reject);
    setTimeout(() => s.end(), 120);
  });
}

describe("pg-unix-relay", () => {
  it("forwards concurrent TCP connections to a Unix socket and back", async () => {
    const dir = mkdtempSync(join(tmpdir(), "pg-relay-test-"));
    const sock = join(dir, "pg.sock");
    const up = await echoServer(sock);
    const relay = await startPgUnixRelay({
      listenHost: "127.0.0.1",
      listenPort: 0,
      unixSocket: sock,
    });
    cleanups.push(async () => {
      up.close();
      relay.close();
      rmSync(dir, { recursive: true, force: true });
    });
    const port = (relay.address() as net.AddressInfo).port;
    const [a, b] = await Promise.all([
      roundtrip(port, "book-1"),
      roundtrip(port, "borrow-2"),
    ]);
    expect(a).toBe("BOOK-1");
    expect(b).toBe("BORROW-2");
  });
});
