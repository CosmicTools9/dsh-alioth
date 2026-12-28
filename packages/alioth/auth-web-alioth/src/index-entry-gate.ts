/**
 * Friendly entry gate for `/` (`index.html`) before the harness device wall.
 *
 * The SPA fallback (`frontend-static`) marks `index.html` as `auth: 'required'`,
 * so an anonymous browser hitting `/` without a launch-token cookie gets a bare
 * `401 unauthorized` from `authorize()` before HTML (and its `tapIndex` login
 * gate script) is ever sent. This `webserver/request` waterfall listener runs
 * ahead of route admission:
 *
 * - requests carrying `?token=` (launch-token exchange) or a `dsh-auth-*` cookie
 *   (an already-admitted browser) delegate untouched;
 * - non-page / non-HTML requests delegate untouched;
 * - anonymous page navigations redirect `302` to `/login`;
 * - navigations holding a valid `alioth_session` redirect `302` to `portalUrl`
 *   (which carries `?token=`) so the browser exchanges for a `dsh-auth-*` cookie
 *   in one hop and lands back on `/` admitted.
 */

import type { IncomingMessage, ServerResponse } from "node:http";
import type { Context } from "@deepseek-ai/cordis";

export interface IndexEntryGateOptions {
  /** Resolves the dsh-alioth user for the request, or null when unauthenticated. */
  readonly userForRequest: (
    request: IncomingMessage,
  ) => Promise<unknown | null>;
  /** Console entry URL carrying the launch token (may be undefined if unminted). */
  readonly portalUrl: (request: IncomingMessage) => string | undefined;
}

export type WebServerRequestNext = () => Promise<void>;

export function createIndexEntryGateListener(options: IndexEntryGateOptions) {
  return async (
    request: IncomingMessage,
    response: ServerResponse,
    next: WebServerRequestNext,
  ): Promise<void> => {
    const method = request.method ?? "GET";
    if (method !== "GET" && method !== "HEAD") {
      await next();
      return;
    }
    const url = new URL(request.url ?? "/", "http://dsh.invalid");
    if (url.pathname !== "/" && url.pathname !== "/index.html") {
      await next();
      return;
    }
    if (url.searchParams.has("token")) {
      await next();
      return;
    }
    const cookieHeader =
      typeof request.headers.cookie === "string" ? request.headers.cookie : "";
    if (/(?:^|;\s*)dsh-auth-/.test(cookieHeader)) {
      await next();
      return;
    }
    const accept = request.headers.accept ?? "";
    const dest = request.headers["sec-fetch-dest"];
    const isPageNavigation =
      dest === "document" ||
      accept === "" ||
      accept === "*/*" ||
      accept.includes("text/html");
    if (!isPageNavigation) {
      await next();
      return;
    }
    const user = await options.userForRequest(request);
    response.writeHead(302, {
      location:
        user === null ? "/login" : (options.portalUrl(request) ?? "/workspace"),
      "cache-control": "no-store",
    });
    response.end();
  };
}

export function mountIndexEntryGate(
  ctx: Context,
  options: IndexEntryGateOptions,
): void {
  const on = ctx.on as unknown as (event: string, listener: unknown) => unknown;
  on.call(ctx, "webserver/request", createIndexEntryGateListener(options));
}
