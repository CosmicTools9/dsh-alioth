import { describe, expect, it, vi } from "vitest";
import type { IncomingMessage, ServerResponse } from "node:http";
import { createIndexEntryGateListener } from "../src/index-entry-gate.ts";

function fakeExchange(
  url: string,
  headers: Record<string, string> = { accept: "text/html" },
  method = "GET",
) {
  const request = { url, method, headers } as unknown as IncomingMessage;
  const writeHead = vi.fn();
  const end = vi.fn();
  const response = { writeHead, end } as unknown as ServerResponse;
  const next = vi.fn(async () => {});
  return { request, response, writeHead, end, next };
}

const portal = "http://192.168.10.251:59595/?token=launch-tok";

describe("index entry gate", () => {
  it("redirects anonymous page navigation on / to /login without calling next", async () => {
    const listener = createIndexEntryGateListener({
      userForRequest: async () => null,
      portalUrl: () => portal,
    });
    const fx = fakeExchange("/");
    await listener(fx.request, fx.response, fx.next);
    expect(fx.writeHead).toHaveBeenCalledWith(302, {
      location: "/login",
      "cache-control": "no-store",
    });
    expect(fx.end).toHaveBeenCalledOnce();
    expect(fx.next).not.toHaveBeenCalled();
  });

  it("redirects a valid alioth session to the token-bearing portal URL", async () => {
    const listener = createIndexEntryGateListener({
      userForRequest: async () => ({ username: "alice" }),
      portalUrl: () => portal,
    });
    const fx = fakeExchange("/", {
      accept: "text/html",
      cookie: "alioth_session=abc",
    });
    await listener(fx.request, fx.response, fx.next);
    expect(fx.writeHead).toHaveBeenCalledWith(302, {
      location: portal,
      "cache-control": "no-store",
    });
    expect(fx.next).not.toHaveBeenCalled();
  });

  it("falls back to /workspace when portalUrl cannot mint an entry URL", async () => {
    const listener = createIndexEntryGateListener({
      userForRequest: async () => ({ username: "alice" }),
      portalUrl: () => undefined,
    });
    const fx = fakeExchange("/");
    await listener(fx.request, fx.response, fx.next);
    expect(fx.writeHead).toHaveBeenCalledWith(302, {
      location: "/workspace",
      "cache-control": "no-store",
    });
  });

  it.each([
    ["carries ?token=", "/?token=abc", { accept: "text/html" }, "GET"],
    [
      "already holds dsh-auth cookie",
      "/",
      { accept: "text/html", cookie: "x=1; dsh-auth-AbC=xyz" },
      "GET",
    ],
    ["fetches non-HTML", "/", { accept: "application/json" }, "GET"],
    ["is a non-GET method", "/", { accept: "text/html" }, "POST"],
    ["is a static asset path", "/assets/index.js", { accept: "*/*" }, "GET"],
  ])(
    "delegates to harness when request %s",
    async (_label, url, headers, method) => {
      const listener = createIndexEntryGateListener({
        userForRequest: async () => null,
        portalUrl: () => portal,
      });
      const fx = fakeExchange(url, headers, method);
      await listener(fx.request, fx.response, fx.next);
      expect(fx.next).toHaveBeenCalledOnce();
      expect(fx.writeHead).not.toHaveBeenCalled();
    },
  );
});
