/**
 * `@dsh-alioth/auth-web-alioth` — the B/S auth surface CARRIER over the
 * `ctx.aliothAuth` capability (auth-alioth owns the service and guards).
 *
 * Two transports, one handler set:
 * - standalone node:http server (config.port, default 3900) — the headless /
 *   direct B/S entry;
 * - harness `webServer` routes (web profile, same-origin with the GUI):
 *   `/login`, `/register`, prefix `/api/auth/*`, plus a tapIndex gate script
 *   that bounces cookie-less visitors to the landing page
 *   (`ctx.aliothLanding`, fallback `/login`) and binds every
 *   `sessions.create` result to the caller's token.
 *
 * Browser form posts (urlencoded) get styled HTML pages; API clients (JSON)
 * get JSON. Logins set an HttpOnly `alioth_session` cookie plus a
 * JS-readable `alioth_user` marker (the gate script's presence check).
 *
 * Client face: `lib/client.js` (dsh.client) renders the logged-in user chip
 * in the harness `shell.overlay` slot.
 * @module @dsh-alioth/auth-web-alioth
 */

import { createServer, type IncomingMessage, type ServerResponse } from 'node:http'
import { randomBytes } from 'node:crypto'
import { readdir, readFile, stat } from 'node:fs/promises'
import { homedir } from 'node:os'
import path from 'node:path'
import { Context } from '@deepseek-ai/cordis'
import type { WorkspaceApp } from '@dsh-alioth/auth-alioth'
import z from '@deepseek-ai/schemastery'
import { buildAppStatus } from './app-status.ts'
import { isPrototypePath, listPrototypes, prototypeUrl } from './prototypes.ts'
import { zipStore } from './zip-store.ts'
import { collectSourcePackage, SourcePackageTooLargeError } from './source-package.ts'
import { collectModelRequestPackageExtras, resolveProvenanceDataRoot } from './model-request-extras.ts'
import { mountIndexEntryGate } from './index-entry-gate.ts'
import {
  appendSourceDownloadAudit,
  loadSigningKey,
  sourceEntitlement,
  type SourceEntitlement,
} from './source-download.ts'
import { signSourceLink, verifySourceLink } from './source-link.ts'
import { LoginThrottle, clientKeyOf } from './throttle.ts'

export const name = 'auth-web-alioth'
export const inject = ['aliothAuth']

export interface Config {
  /** HTTP port for the standalone auth server. */
  readonly port: number
  /** Session lifetime in seconds (cookie Max-Age); default 7 days. */
  readonly sessionTtlSeconds?: number
  /** When the harness `webServer` service is present (web profile), mount the
   * same-origin auth surface + login gate on it. Default true. */
  readonly webGate?: boolean
  /** Pre-Proc artifact tree root — anchors the 成品预览 static surface
   * (`/preview/…`, served from its parent content root). Defaults to
   * ALIOTH_PRE_PROC_ROOT ?? ~/.dsh-alioth/Pre-Proc (the workspace convention). */
  readonly preProcRoot?: string
  /**
   * Public origin of a reverse-proxied deployment (`https://cosmic-tools.shop`),
   * env override `ALIOTH_PUBLIC_ORIGIN` wins. Set it whenever a gateway
   * terminates on a different port/authority than the harness bind address:
   * the console handoff URL and the workspace links must name the address the
   * browser actually reached, and the bind address (127.0.0.1:3100 here) is
   * neither public nor port-accurate behind the proxy. Absent, the origin is
   * derived from the request Host plus the bound port (direct LAN shape).
   */
  readonly publicOrigin?: string
  /** Mainland-China ICP filing number rendered in the auth-page footer
   * (env `ALIOTH_ICP` wins). Empty — the default — renders nothing. */
  readonly icp?: string
  /**
   * Source-download link lifetime in seconds (default 15 minutes). The link
   * window is the second of two clocks: the entitlement (subscription period)
   * decides whether a download may be requested at all, this decides how long the
   * issued link stays redeemable.
   */
  readonly sourceLinkTtlSeconds?: number
}

export const Config: z<Config> = z.object({
  port: z.number().default(3900),
  sessionTtlSeconds: z.number().default(7 * 24 * 3600),
  webGate: z.boolean().default(true),
  preProcRoot: z.string(),
  publicOrigin: z.string().default(''),
  icp: z.string().default(''),
  sourceLinkTtlSeconds: z.number().default(15 * 60),
})

/** 备案 footer for the styled pages, or '' when no filing number is configured.
 * Links to the MIIT filing system, which is what the filing rules expect. */
function icpFooter(icp: string | undefined): string {
  const value = (icp ?? '').trim()
  if (value === '') return ''
  return `<footer class="icp"><a href="https://beian.miit.gov.cn/" target="_blank" rel="noopener noreferrer">${esc(value)}</a></footer>`
}

/**
 * Resolve the deployment's public origin: env override, then config. Absent
 * everywhere the carrier keeps deriving it per request. A malformed value is a
 * deployment mistake and fails loudly at mount instead of emitting dead links.
 */
export function resolvePublicOrigin(envValue: string | undefined, configured: string | undefined): string | undefined {
  const raw = envValue !== undefined && envValue !== '' ? envValue : configured
  if (raw === undefined || raw === '') return undefined
  let url: URL
  try {
    url = new URL(raw)
  } catch {
    throw new Error(`auth-web-alioth: publicOrigin is not a URL: ${JSON.stringify(raw)}`)
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') {
    throw new Error(`auth-web-alioth: publicOrigin must be http(s): ${JSON.stringify(raw)}`)
  }
  if (url.pathname !== '/' || url.search !== '' || url.hash !== '') {
    throw new Error(`auth-web-alioth: publicOrigin must be an origin without path/query: ${JSON.stringify(raw)}`)
  }
  return url.origin
}

/** The landing capability face (structural — landing-alioth provides it). */
interface LandingLike {
  readonly path: string
  readonly html: string
}

/** Structural face of the harness `webServer` service — no runtime dependency
 * on dsh-host-webserver; composed web deployments provide the real one. */
interface WebServerLike {
  register(route: {
    kind: 'exact' | 'prefix'
    path: string
    /**
     * Admission policy for the rc.3 `webserver/authorize` bail. Unannotated
     * routes default to 'required' — a harness peer (launch token), which an
     * anonymous browser does not hold, so the page would 401 before our
     * in-handler cookie gate could redirect it to /login. Every route here is
     * 'anonymous': the product's own auth (alioth_session cookie) is enforced
     * inside the handlers.
     */
    auth?: 'anonymous' | 'required' | 'deny'
    handler: (req: IncomingMessage, res: ServerResponse) => void | Promise<void>
  }): () => void
  tapIndex(transform: (html: string) => string): () => void
  /** Listen address (optional: the real service exposes both). */
  readonly host?: string
  /** Listening port (optional; the OS-assigned value when configured 0). */
  readonly port?: number
}

function asWebServer(value: unknown): WebServerLike | undefined {
  if (typeof value !== 'object' || value === null) {
    return undefined
  }
  const candidate = value as Record<string, unknown>
  return typeof candidate.register === 'function' && typeof candidate.tapIndex === 'function'
    ? value as WebServerLike
    : undefined
}

/** Structural face of the harness `connection` service — optional like
 * webServer: present in web profiles (client-connection mounted), absent in
 * headless ones. registerAccountResolver lets the host login map each
 * request's cookie jar to the signed-in account, so host-side surfaces
 * (workspace pickers) isolate per user without client participation.
 * (0.2.2-rc.3: the console launch URL moved off this service — the process
 * token now lives in the authentication-token plugin, minted through the
 * `webserver/entry-url` event; see portalUrl below.) */
interface ConnectionLike {
  registerAccountResolver?(resolver: (headers: { cookie?: string; host?: string }) => string | null | Promise<string | null>): () => void
}

function asConnection(value: unknown): ConnectionLike | undefined {
  if (typeof value !== 'object' || value === null) {
    return undefined
  }
  const candidate = value as Record<string, unknown>
  return typeof candidate.registerAccountResolver === 'function'
    ? value as ConnectionLike
    : undefined
}

/** One startup-entry URL appended by a `webserver/entry-url` listener — the
 * authentication-token plugin pushes the launch-tokened console URL here. */
interface PortalEntryUrl {
  url: string
  open?: boolean
}

// ── request/response helpers ────────────────────────────────────────────

/** Parse the request body for both content types the B/S surface uses:
 * application/json (API clients) and application/x-www-form-urlencoded
 * (browser form submissions from the login/register pages). */
/**
 * Deployment data root: `workflows/` (AppAgent run state) and `deferred/` (pending
 * gates) live under it. Read through the env service when it is mounted — the same
 * root the verify/workflow tools write to — and mirror its default otherwise, so a
 * console-only tree still reports real paths instead of failing.
 */
function dataRootOf(ctx: Context): string {
  try {
    const env = (ctx.get as (name: string) => unknown).call(ctx, 'aliothEnv') as { dataRoot?: () => string } | undefined
    const value = typeof env?.dataRoot === 'function' ? env.dataRoot() : undefined
    if (typeof value === 'string' && value !== '') return value
  } catch {
    // Service absent: fall through to the deployment default.
  }
  return process.env.ALIOTH_DATA_ROOT
    ?? path.join(process.env.XDG_DATA_HOME ?? path.join(homedir(), '.local', 'share'), 'dsh-alioth')
}

/**
 * The deployment's model, read through the optional env service. `modelInfo()` resolves the
 * configured model source alone — no database, no registry bootstrap — so the read-only panel
 * can name the model without a side effect. Null when the service is absent or unresolvable:
 * the panel then says "unknown" rather than inventing a version.
 */
async function modelInfoOf(ctx: Context): Promise<{ readonly version: string; readonly sourceRef: string } | null> {
  try {
    const env = (ctx.get as (name: string) => unknown).call(ctx, 'aliothEnv') as { modelInfo?: () => Promise<{ version: string; sourceRef: string }> } | undefined
    if (typeof env?.modelInfo !== 'function') return null
    const info = await env.modelInfo()
    return { version: info.version, sourceRef: info.sourceRef }
  } catch {
    return null
  }
}

/**
 * Structural face of the billing capability (absent in trees that do not mount it).
 * The entitlement decision point is preferred when present (one seam decides);
 * `sourceLicense` stays as the fallback for an older billing line. Only the L2
 * authorization is read either way: wiring the download to `getSubscription` would
 * sell the ¥4,999 tier for the ¥1,399 one.
 */
interface BillingLike {
  sourceLicense(userId: string): Promise<{ readonly until: Date } | null>
  entitlement?(actor: { readonly id: string; readonly role: 'admin' | 'user' }, capability: string): Promise<{
    readonly allowed: boolean
    readonly until: Date | null
    readonly reason: string
  }>
  audit?(actor: string, event: string, target?: string, evidence?: string): Promise<void>
}

function billingOf(ctx: Context): BillingLike | undefined {
  try {
    const value = (ctx.get as (name: string) => unknown).call(ctx, 'aliothBilling')
    return typeof value === 'object' && value !== null && typeof (value as BillingLike).sourceLicense === 'function'
      ? value as BillingLike
      : undefined
  } catch {
    return undefined
  }
}

/** The billing capability's audit seam, when mounted (C6: auth events join it). */
function auditOf(ctx: Context): NonNullable<BillingLike['audit']> | undefined {
  return billingOf(ctx)?.audit
}

/**
 * Whether this account may download source right now: an L2 authorization, read
 * from the billing capability. Fail-closed — a tree without that capability grants
 * nothing (an unmounted plugin must not read as "everyone is licensed").
 *
 * A store that THROWS is deliberately not swallowed here: it becomes a visible
 * error, because a database outage must not read to a paying customer as "you have
 * no license".
 */
async function sourceAccessOf(ctx: Context, userId: string): Promise<SourceEntitlement> {
  const billing = billingOf(ctx)
  if (billing === undefined) return { entitled: false, until: null, reason: 'none' }
  // The entitlement decision point is THE seam when the billing line has it.
  if (typeof billing.entitlement === 'function') {
    const decision = await billing.entitlement({ id: userId, role: 'user' }, 'source-download')
    const until = decision.until === null ? null : decision.until.toISOString()
    if (decision.allowed) return { entitled: true, until, reason: 'licensed' }
    return { entitled: false, until, reason: decision.until === null ? 'none' : 'expired' }
  }
  const license = await billing.sourceLicense(userId)
  return sourceEntitlement(license, new Date())
}

/** Signing key per data root, memoized for the process lifetime. */
const signingKeys = new Map<string, Promise<Uint8Array>>()

function signingKey(ctx: Context): Promise<Uint8Array> {
  const file = path.join(dataRootOf(ctx), 'source-signing.key')
  const cached = signingKeys.get(file)
  if (cached !== undefined) return cached
  const loading = loadSigningKey(file)
  signingKeys.set(file, loading)
  return loading
}

/** Where redeemed downloads are recorded (one JSON line each). */
function downloadAuditFile(ctx: Context): string {
  return path.join(dataRootOf(ctx), 'source-downloads.jsonl')
}

function readBody(request: IncomingMessage): Promise<Record<string, unknown>> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = []
    request.on('data', chunk => { chunks.push(Buffer.from(chunk)) })
    request.on('end', () => {
      const raw = Buffer.concat(chunks).toString('utf8')
      const contentType = request.headers['content-type'] ?? ''
      try {
        if (contentType.includes('application/json')) {
          resolve(JSON.parse(raw || '{}') as Record<string, unknown>)
        } else if (contentType.includes('application/x-www-form-urlencoded')) {
          const params = new URLSearchParams(raw)
          const body: Record<string, unknown> = {}
          for (const [key, value] of params.entries()) {
            body[key] = value
          }
          resolve(body)
        } else {
          resolve({})
        }
      } catch (error) {
        reject(new Error(`invalid request body: ${error instanceof Error ? error.message : String(error)}`))
      }
    })
    request.on('error', reject)
  })
}

function sendJson(response: ServerResponse, status: number, body: unknown, headers: Record<string, string | string[]> = {}): void {
  const payload = JSON.stringify(body)
  response.writeHead(status, {
    'content-type': 'application/json; charset=utf-8',
    'content-length': Buffer.byteLength(payload),
    ...headers,
  })
  response.end(payload)
}

function bearerToken(request: IncomingMessage): string | null {
  const header = request.headers.authorization
  if (header === undefined) {
    return null
  }
  const match = /^Bearer\s+(.+)$/i.exec(header)
  return match === null ? null : match[1]!
}

/** HTML-escape user-adjacent strings before interpolating into pages. */
function esc(text: string): string {
  return text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;')
}

/** Browser-facing error text: strip the service prefix, keep the reason. */
function friendlyError(error: unknown, op: 'login' | 'register'): string {
  const message = error instanceof Error ? error.message : String(error)
  if (op === 'login' && /invalid credentials/.test(message)) {
    return '用户名或密码错误'
  }
  return message.replace(/^aliothAuth\.\w+: /, '')
}

/** Browser form posts (urlencoded) get styled HTML; API clients (json) get JSON. */
function isFormPost(request: IncomingMessage): boolean {
  return (request.headers['content-type'] ?? '').includes('application/x-www-form-urlencoded')
}

// ── styled auth pages (visual kin of landing.html) ──────────────────────

/** Shared dark-tech chrome for the B/S auth pages — same palette, zero
 * external assets. */
function sendAuthPage(response: ServerResponse, status: number, title: string, body: string, headers: Record<string, string | string[]> = {}, icp = ''): void {
  response.writeHead(status, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-cache', ...headers })
  response.end(`<!doctype html><html lang="zh"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="icon" type="image/svg+xml" href="/favicon.svg" media="(prefers-color-scheme: light)">
<link rel="icon" type="image/svg+xml" href="/favicon-dark.svg" media="(prefers-color-scheme: dark)">
<link rel="icon" href="/favicon.ico" sizes="16x16 32x32">
<link rel="apple-touch-icon" href="/apple-touch-icon.png">
<meta name="theme-color" content="#ffffff" media="(prefers-color-scheme: light)">
<meta name="theme-color" content="#151517" media="(prefers-color-scheme: dark)">
<title>${title} — Alioth AppCreator</title>
<style>
/* Palette mirrors the DeepSeek Harness design tokens
   (deepseek-harness packages/client/ui-theme/src/styles/design-platform.css):
   light/dark semantic aliases, brand = neutral primary, accent = DeepSeek blue. */
:root{color-scheme:light dark;--bg:#fff;--panel:#f5f6f7;--input:#f9fafb;--line:rgba(0,0,0,.10);
--text:#0f1115;--dim:#61666b;--accent:#0f1115;--accent-fg:#fff;--accent-2:#4176e6;
--ok:#22c55e;--warn:#f59e0b;--error:#ec1313;
--mono:"SF Mono","JetBrains Mono","Fira Code",Consolas,"Liberation Mono",Menlo,Courier,"PingFang SC","Microsoft YaHei",monospace}
@media(prefers-color-scheme:dark){:root{--bg:#151517;--panel:#232324;--input:#1b1b1c;
--line:rgba(255,255,255,.12);--text:#f9fafb;--dim:#cfd3d6;--accent:#f9fafb;--accent-fg:#0f1115;
--accent-2:#7aaaff;--error:#f25a5a}}
*{box-sizing:border-box;margin:0;padding:0}
body{background:var(--bg);color:var(--text);min-height:100vh;display:flex;flex-direction:column;
font-family:-apple-system,BlinkMacSystemFont,"Segoe UI","PingFang SC","Hiragino Sans GB","Microsoft YaHei","Helvetica Neue",Helvetica,Arial,sans-serif;line-height:1.6}
a{color:var(--accent-2);text-decoration:none}
nav{display:flex;justify-content:space-between;align-items:center;
max-width:1080px;width:100%;margin:0 auto;padding:1.25rem 1.5rem}
.wordmark{font-family:var(--mono);font-weight:700;letter-spacing:.04em}
.wordmark span{color:var(--accent-2)}
main{flex:1;display:flex;align-items:center;justify-content:center;padding:2rem 1.5rem}
.card{background:var(--panel);border:1px solid var(--line);border-radius:10px;
padding:2rem;width:100%;max-width:24rem}
.card h1{font-size:1.4rem;margin-bottom:1.25rem}
form{display:grid;gap:.9rem}
label{display:grid;gap:.35rem;font-size:.88rem;color:var(--dim)}
input{background:var(--input);border:1px solid var(--line);border-radius:6px;color:var(--text);
padding:.55rem .7rem;font-size:.95rem;outline:none;transition:border-color .2s}
input:focus{border-color:var(--accent-2)}
button{margin-top:.4rem;background:var(--accent);border:1px solid var(--accent);border-radius:6px;
color:var(--accent-fg);font-weight:600;font-size:.95rem;padding:.6rem;cursor:pointer}
button:hover{filter:brightness(.94)}
.banner{border-radius:6px;padding:.55rem .8rem;font-size:.88rem;margin-bottom:1rem}
.banner.error{border:1px solid var(--error);color:var(--error);background:color-mix(in srgb,var(--error) 8%,transparent)}
.banner.ok{border:1px solid var(--ok);color:var(--text);background:color-mix(in srgb,var(--ok) 10%,transparent)}
.alt{margin-top:1.1rem;font-size:.85rem;color:var(--dim)}
footer.icp{text-align:center;font-size:.8rem;color:var(--dim);padding:1.5rem 0 2rem}
.pv-h{font-size:.85rem;color:var(--dim);margin:1rem 0 .4rem;text-transform:uppercase;letter-spacing:.06em}
.pv{list-style:none;padding:0;display:grid;gap:.35rem}
.pv a{font-family:var(--mono);font-size:.85rem}
.hint{font-size:.85rem;color:var(--dim);margin:.9rem 0 .4rem}
.token{font-family:var(--mono);font-size:.8rem;word-break:break-all;background:var(--input);
border:1px solid var(--line);border-radius:6px;padding:.7rem;color:var(--accent-2);user-select:all}
code{font-family:var(--mono);color:var(--accent-2)}
</style></head><body>
<nav><a class="wordmark" href="/">Alioth<span>·</span>AppCreator</a></nav>
<main><div class="card"><h1>${title}</h1>${body}</div></main>
${icpFooter(icp)}
</body></html>`)
}

function loginForm(error: string, ssoHref = ''): string {
  const sso = ssoHref === '' ? '' : `
<form method="get" action="${esc(ssoHref)}"><button>通过统一身份（SSO）登录</button></form>
<p class="alt">或使用本地账号</p>`
  return `${error === '' ? '' : `<p class="banner error">${esc(error)}</p>`}
${sso}
<form method="post" action="/api/auth/login">
<label>用户名<input name="username" required autocomplete="username"></label>
<label>密码<input name="password" type="password" required autocomplete="current-password"></label>
<button>登录</button></form>
<p class="alt">还没有账号？<a href="/register">注册</a> · <a href="/">返回首页</a></p>`
}

function registerForm(error: string): string {
  return `${error === '' ? '' : `<p class="banner error">${esc(error)}</p>`}
<form method="post" action="/api/auth/register">
<label>用户名（小写字母/数字/连字符，≥3 位）<input name="username" required autocomplete="username"></label>
<label>密码（≥8 位）<input name="password" type="password" required autocomplete="new-password"></label>
<button>注册</button></form>
<p class="alt">已有账号？<a href="/login">登录</a> · <a href="/">返回首页</a></p>`
}

/** One-time token reveal after a browser form login/register. */
function successBody(action: string, token: string, namespace: string, workspaceHref: string): string {
  const handoff = workspaceHref === '/'
    ? `<p class="alt"><a href="/">进入工作台</a></p>`
    : `<form method="post" action="${esc(workspaceHref)}/api/auth/accept" style="margin-top:1rem">
<input type="hidden" name="token" value="${token}">
<button>进入工作台</button></form>`
  return `<p class="banner ok">${action}成功 — 命名空间 <code>${esc(namespace)}</code></p>
<p class="hint">会话令牌（仅此一次显示，请立即保存）：</p>
<p class="token">${token}</p>
${handoff}`
}

/** Structural auth face the preview surface needs (satisfied by ctx.aliothAuth). */
interface PreviewAuth {
  userForToken(token: string | null): Promise<{ namespace: string; role: 'admin' | 'user' } | null>
}

// ── 成品预览 static surface (/preview/*) ─────────────────────────────────

/** Content root for the preview surface: parent of the Pre-Proc root (the
 * upstream repo-root layout — built prototypes reference provisioned assets
 * via relative paths, so the whole content root must be served together). */
function preProcRoot(config: Config): string {
  const configured = config.preProcRoot
  return path.resolve(
    configured === undefined || configured === ''
      ? path.join(homedir(), '.dsh-alioth', 'Pre-Proc')
      : configured,
  )
}

function previewContentRoot(config: Config): string {
  return path.dirname(preProcRoot(config))
}

const PREVIEW_CONTENT_TYPES: Readonly<Record<string, string>> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.ico': 'image/x-icon',
  '.woff2': 'font/woff2',
  '.woff': 'font/woff',
  '.ttf': 'font/ttf',
  '.map': 'application/json',
}

/** One prototype build (a-v{N}.html) of one app. */
export interface PrototypeBuild {
  readonly namespace: string
  readonly app: string
  readonly file: string
  /** `/preview/...` href for the browser. */
  readonly href: string
  readonly size: number
  readonly mtimeMs: number
}

/** List prototype builds for one namespace, latest first. */
export async function listPrototypeBuilds(preProcRoot: string, namespace: string): Promise<PrototypeBuild[]> {
  const appsDir = path.join(preProcRoot, namespace, 'Prototypes', 'Apps')
  const builds: { app: string; file: string; size: number; mtimeMs: number }[] = []
  try {
    for (const appEntry of await readdir(appsDir, { withFileTypes: true })) {
      if (!appEntry.isDirectory()) continue
      const appDir = path.join(appsDir, appEntry.name)
      for (const fileEntry of await readdir(appDir, { withFileTypes: true })) {
        if (!fileEntry.isFile() || !/^a-v\d+\.html$/.test(fileEntry.name)) continue
        const full = path.join(appDir, fileEntry.name)
        const info = await stat(full)
        builds.push({ app: appEntry.name, file: fileEntry.name, size: info.size, mtimeMs: info.mtimeMs })
      }
    }
  } catch {
    return []
  }
  return builds
    .sort((a, b) => a.app.localeCompare(b.app) || b.file.localeCompare(a.file, undefined, { numeric: true }))
    .map(build => ({
      ...build,
      href: `/preview/Pre-Proc/${encodeURIComponent(namespace)}/Prototypes/Apps/${encodeURIComponent(build.app)}/${build.file}`,
      namespace,
    }))
}

/**
 * Serve one `/preview/*` request: session-gated, namespace-isolated
 * (`Pre-Proc/{ns}/**` only for the owning user or admin; shared design
 * assets under `.agents/` are read-only for all authenticated users),
 * traversal-guarded, directories never listed.
 */
async function handlePreview(
  request: IncomingMessage,
  response: ServerResponse,
  contentRoot: string,
  auth: PreviewAuth,
): Promise<void> {
  const user = await auth.userForToken(bearerToken(request) ?? cookieToken(request))
  if (user === null) {
    sendJson(response, 401, { error: 'unauthorized' })
    return
  }
  const url = new URL(request.url ?? '/', 'http://localhost')
  const rel = decodeURIComponent(url.pathname.slice('/preview/'.length))
  if (rel === '' || rel.includes('\0') || rel.split('/').some(segment => segment === '..' || segment === '')) {
    sendJson(response, 404, { error: 'not found' })
    return
  }
  // Prototypes only. Source is a paid, time-limited download, so the console
  // serves nothing else: `isPrototypePath` is the same allowlist behind the 原型
  // tab's listing, and the namespace check keeps one account out of another's
  // tree. `.agents/` stays shared — those are design assets prototypes import.
  if (!rel.startsWith('.agents/')) {
    const ns = rel.split('/')[1] ?? ''
    if (!isPrototypePath(rel) || (user.role !== 'admin' && ns !== user.namespace)) {
      // Silent 404 — never leak whether a hidden path exists.
      sendJson(response, 404, { error: 'not found' })
      return
    }
  }
  const full = path.resolve(contentRoot, rel)
  if (!full.startsWith(contentRoot + path.sep)) {
    sendJson(response, 404, { error: 'not found' })
    return
  }
  let info
  try {
    info = await stat(full)
  } catch {
    sendJson(response, 404, { error: 'not found' })
    return
  }
  if (!info.isFile()) {
    sendJson(response, 404, { error: 'not found' })
    return
  }
  const type = PREVIEW_CONTENT_TYPES[path.extname(full).toLowerCase()] ?? 'application/octet-stream'
  response.writeHead(200, { 'content-type': type, 'content-length': info.size, 'cache-control': 'no-cache' })
  response.end(await readFile(full))
}



/** Extended chrome: wider card + list rows for the workspace browser. */
function sendWorkspacePage(
  response: ServerResponse,
  mode: 'standard' | 'unlimited',
  viewerNamespace: string,
  list: ReadonlyArray<{
    namespace: string
    preProcPath: string
    deployPath: string
    apps: ReadonlyArray<WorkspaceApp>
  }>,
  error = '',
  prototypes: ReadonlyArray<{ namespace: string; app: string; href: string; file: string; size: number }> = [],
): void {
  const title = mode === 'unlimited' ? '工作区' : '应用'
  // A workspace is an app (`Pre-Proc/{ns}/Apps/{name}`), so the create/rename
  // controls act on that single level only: the name is one path segment and
  // the parent is fixed. Renaming is therefore always in place — there is no
  // level to move to. Controls stay on the viewer's own namespace.
  // The name always shows; only the rename control is scoped to the viewer's
  // own namespace (an app in someone else's namespace is read-only here).
  const appControl = (app: WorkspaceApp): string => `
  <form method="post" action="/api/alioth/apps/rename" class="rename">
    <input type="hidden" name="from" value="${esc(app.code)}">
    <input name="to" value="${esc(app.code)}" pattern="[a-zA-Z0-9][a-zA-Z0-9-]*" required
      aria-label="应用名（工作区名）" title="单段名称：字母/数字/连字符">
    <button>改名</button>
  </form>`
  const rows = list.map(ws => `
<article class="ws">
  <header><h2>${esc(ws.namespace)}</h2>${mode === 'unlimited'
    ? `<span class="count">${ws.apps.length} 个应用</span>` : ''}</header>
  ${mode === 'unlimited' ? `
  <p class="paths"><code>Pre-Proc/${esc(ws.namespace)}/</code></p>
  <p class="paths"><code>Deploy/${esc(ws.namespace)}/</code></p>` : ''}
  ${ws.apps.length === 0 ? '<p class="dim">暂无应用 — 在下方新建，或直接在对话中让 Alioth 助手创建</p>' : `
  <ul class="apps">${ws.apps.map(app => `<li><span class="code">${esc(app.code)}</span>${
    app.name === '' ? '' : `<span class="appname">${esc(app.name)}</span>`}${
    app.declaredCode === undefined
      ? ''
      : `<span class="warn" title="该应用的 app.json 声明的 code 与目录名不一致（工作区身份是目录名）；改名到目录名即可同步">app.json: ${esc(app.declaredCode)}</span>`}${
    ws.namespace === viewerNamespace ? appControl(app) : ''}</li>`).join('')}</ul>`}
  ${(() => {
    const builds = prototypes.filter(p => p.namespace === ws.namespace)
    if (builds.length === 0) return ''
    return `<h3 class="pv-h">成品预览</h3><ul class="pv">${builds.map(b => `
      <li><a href="${esc(b.href)}">${esc(b.app)} · ${esc(b.file)}</a><span class="dim">（${Math.max(1, Math.round(b.size / 1024))} KB）</span></li>`).join('')}</ul>`
  })()}
</article>`).join('')
  const form = mode === 'unlimited' ? `
<form method="post" action="/api/workspace" class="create">
${error === '' ? '' : `<p class="banner error">${esc(error)}</p>`}
<label>新建自定义工作区（namespace）<input name="namespace" pattern="[A-Z][a-zA-Z0-9-]*" placeholder="如 ProjectA" required></label>
<button>创建</button>
</form>` : `
<form method="post" action="/api/alioth/apps" class="create">
${error === '' ? '' : `<p class="banner error">${esc(error)}</p>`}
<label>新建应用（= 新建工作区）<input name="name" pattern="[a-zA-Z0-9][a-zA-Z0-9-]*" placeholder="如 inventory" required></label>
<button>创建</button>
</form>`
  response.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-cache' })
  response.end(`<!doctype html><html lang="zh"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="icon" type="image/svg+xml" href="/favicon.svg" media="(prefers-color-scheme: light)">
<link rel="icon" type="image/svg+xml" href="/favicon-dark.svg" media="(prefers-color-scheme: dark)">
<link rel="icon" href="/favicon.ico" sizes="16x16 32x32">
<link rel="apple-touch-icon" href="/apple-touch-icon.png">
<meta name="theme-color" content="#ffffff" media="(prefers-color-scheme: light)">
<meta name="theme-color" content="#151517" media="(prefers-color-scheme: dark)">
<title>${title} — Alioth AppCreator</title>
<style>
/* Palette mirrors the DeepSeek Harness design tokens
   (deepseek-harness packages/client/ui-theme/src/styles/design-platform.css). */
:root{color-scheme:light dark;--bg:#fff;--panel:#f5f6f7;--input:#f9fafb;--line:rgba(0,0,0,.10);
--text:#0f1115;--dim:#61666b;--accent:#0f1115;--accent-fg:#fff;--accent-2:#4176e6;
--ok:#22c55e;--warn:#f59e0b;--error:#ec1313;
--mono:"SF Mono","JetBrains Mono","Fira Code",Consolas,"Liberation Mono",Menlo,Courier,"PingFang SC","Microsoft YaHei",monospace}
@media(prefers-color-scheme:dark){:root{--bg:#151517;--panel:#232324;--input:#1b1b1c;
--line:rgba(255,255,255,.12);--text:#f9fafb;--dim:#cfd3d6;--accent:#f9fafb;--accent-fg:#0f1115;
--accent-2:#7aaaff;--error:#f25a5a}}
*{box-sizing:border-box;margin:0;padding:0}
body{background:var(--bg);color:var(--text);min-height:100vh;display:flex;flex-direction:column;
font-family:-apple-system,BlinkMacSystemFont,"Segoe UI","PingFang SC","Hiragino Sans GB","Microsoft YaHei","Helvetica Neue",Helvetica,Arial,sans-serif;line-height:1.6}
a{color:var(--accent-2);text-decoration:none}
nav{display:flex;justify-content:space-between;align-items:center;
max-width:1080px;width:100%;margin:0 auto;padding:1.25rem 1.5rem}
.wordmark{font-family:var(--mono);font-weight:700;letter-spacing:.04em}
.wordmark span{color:var(--accent-2)}
.chat{font-size:.9rem;border:1px solid var(--line);border-radius:999px;
padding:.35rem .9rem;color:var(--accent-2)}
.chat:hover{border-color:var(--accent-2);background:color-mix(in srgb,var(--accent-2) 8%,transparent)}
main{flex:1;width:100%;max-width:1080px;margin:0 auto;padding:0 1.5rem 3rem}
h1{font-size:1.4rem;margin:1rem 0 1.25rem}
.ws{background:var(--panel);border:1px solid var(--line);border-radius:10px;
padding:1.1rem 1.25rem;margin-bottom:1rem}
.ws header{display:flex;justify-content:space-between;align-items:baseline;gap:1rem}
.ws h2{font-family:var(--mono);font-size:1.05rem;color:var(--accent-2)}
.count{font-size:.8rem;color:var(--dim)}
.paths{font-size:.82rem;color:var(--dim);margin-top:.35rem}
.paths code{color:var(--accent-2)}
.dim{color:var(--dim);font-size:.88rem;margin-top:.5rem}
.apps{list-style:none;margin-top:.6rem;display:grid;gap:.3rem}
.apps li{font-size:.92rem;display:flex;align-items:center;gap:.6rem;flex-wrap:wrap}
.apps .code{font-family:var(--mono);color:var(--text)}
.apps .appname{font-size:.85rem;color:var(--dim)}
.apps .warn{font-family:var(--mono);font-size:.78rem;color:var(--text);border:1px solid var(--warn);border-radius:999px;padding:.05rem .5rem}
.rename{display:flex;align-items:center;gap:.4rem;margin-left:auto}
.rename input{background:var(--input);border:1px solid var(--line);border-radius:6px;
color:var(--text);padding:.28rem .5rem;font-size:.85rem;font-family:var(--mono);width:11rem}
.rename input:focus{border-color:var(--accent-2);outline:none}
.rename button{background:transparent;border:1px solid var(--line);border-radius:6px;
color:var(--accent-2);padding:.28rem .7rem;font-size:.82rem;cursor:pointer}
.rename button:hover{border-color:var(--accent-2)}
.back{margin-top:1.25rem;font-size:.85rem;color:var(--dim)}
.create{background:var(--panel);border:1px solid var(--line);border-radius:10px;
padding:1rem 1.25rem;margin-bottom:1rem;display:grid;gap:.7rem;max-width:30rem}
.create label{display:grid;gap:.35rem;font-size:.85rem;color:var(--dim)}
.create input{background:var(--input);border:1px solid var(--line);border-radius:6px;
color:var(--text);padding:.5rem .7rem;font-size:.95rem;outline:none;font-family:var(--mono)}
.create input:focus{border-color:var(--accent-2)}
.create button{background:var(--accent);border:1px solid var(--accent);border-radius:6px;
color:var(--accent-fg);font-weight:600;padding:.5rem 1.2rem;cursor:pointer;justify-self:start}
.banner.error{border:1px solid var(--error);color:var(--error);background:color-mix(in srgb,var(--error) 8%,transparent);
border-radius:6px;padding:.5rem .8rem;font-size:.85rem}
</style></head><body>
<nav><a class="wordmark" href="/">Alioth<span>·</span>AppCreator</a>
<a class="chat" href="/api/auth/portal">对话 · 创建应用 →</a></nav>
<main><h1>${title}</h1>${form}
${rows === '' ? '<p class="dim">（空）</p>' : rows}
<p class="back"><a href="/usercenter">← 用户中心</a> · <a href="/workspace">刷新</a> · <a href="/api/auth/portal">进入对话</a></p></main>
</body></html>`)
}

// ── cookies ──────────────────────────────────────────────────────────────
/** HttpOnly session cookie (server-side authority). */
const SESSION_COOKIE = 'alioth_session'
/** JS-readable marker cookie: the tapIndex gate script checks presence only. */
const MARKER_COOKIE = 'alioth_user'

/**
 * Session cookies. `Secure` follows the deployment's public origin: an https
 * origin (reverse-proxied B/S) gets Secure cookies so the session never rides
 * a plaintext hop; direct-LAN http deployments stay cookie-working.
 */
function authCookies(token: string, username: string, maxAgeSeconds: number, secure = false): string[] {
  const flags = `HttpOnly; Path=/; SameSite=Lax${secure ? '; Secure' : ''}; Max-Age=${maxAgeSeconds}`
  return [
    `${SESSION_COOKIE}=${token}; ${flags}`,
    `${MARKER_COOKIE}=${encodeURIComponent(username)}; Path=/; SameSite=Lax${secure ? '; Secure' : ''}; Max-Age=${maxAgeSeconds}`,
  ]
}

const CLEAR_COOKIES: string[] = [
  `${SESSION_COOKIE}=; HttpOnly; Path=/; SameSite=Lax; Max-Age=0`,
  `${MARKER_COOKIE}=; Path=/; SameSite=Lax; Max-Age=0`,
]

/** Session token from a Cookie header value, else null. */
function tokenFromCookieHeader(header: string | undefined): string | null {
  if (header === undefined) {
    return null
  }
  for (const part of header.split(';')) {
    const [name, ...rest] = part.trim().split('=')
    if (name === SESSION_COOKIE) {
      return rest.join('=')
    }
  }
  return null
}

/** Session token from the HttpOnly cookie (browser clients), else null. */
function cookieToken(request: IncomingMessage): string | null {
  return tokenFromCookieHeader(request.headers.cookie)
}

// ── gate script (tapIndex) ──────────────────────────────────────────────

function gateScript(landingPath: string, preProcRoot: string): string {
  // The account's default app IS the product's fallback workspace, so the
  // deployment declares it here: every Session the tree cannot account for
  // belongs under it, and the console never renders an ungrouped bucket. The
  // path is computed from the server's own root, so the client needs no request
  // of its own (the harness reads the flag while restoring, before any fetch
  // could answer).
  const appRoot = preProcRoot.endsWith('/') ? preProcRoot : `${preProcRoot}/`
  return `<script>(function(){`
    + `if(!/(^|;)\\s*${MARKER_COOKIE}=/.test(document.cookie)){location.replace('${landingPath}');return;}`
    // AppCreator session gate: every New Session must choose the target app
    // first (the harness picker gate reads this localStorage flag); the
    // caller's namespace filter hides other accounts' workspaces from the
    // workspace lists (workspace paths carry /Pre-Proc/<namespace>/).
    + `try{var nu=decodeURIComponent((document.cookie.match(/(^|;)\\s*${MARKER_COOKIE}=([^;]*)/)||[])[2]||'');`
    + `localStorage.setItem('dsh.uiWorkspace.pickOnNewSession','1');`
    + `localStorage.setItem('dsh.uiWorkspace.appPicking','1');`
    + `if(nu){localStorage.setItem('dsh.uiWorkspace.namespaceFilter','U-'+nu);`
    // 兜底：default 应用就是兜底工作区（每账号预置）——无归属会话落到它下面，不再出现「未分组」。
    + `localStorage.setItem('dsh.uiWorkspace.fallbackWorkspacePath',${JSON.stringify(appRoot)}+'U-'+nu+'/Apps/default')}}catch(e){}`
    // Identity is bound SERVER-side (`auth-alioth` listens for `session/created`
    // and reads the harness's connection account). This script used to sniff a
    // `/api/session/create` REST response to POST `/api/auth/bind`; the harness
    // creates sessions over its service transport, so that path never matched and
    // the binding silently stopped happening (found on m2: a session ran under
    // another account's namespace). Keeping a sniffer for a transport we do not
    // own was the defect — the cookie gate above is the only job left here.
    // `POST /api/auth/bind` remains for non-browser clients that own their token.
    + `})();</script>`
}

export function apply(ctx: Context, config: Config): void {
  const ttlSeconds = config.sessionTtlSeconds ?? 7 * 24 * 3600
  const auth = () => ctx.aliothAuth
  /** Deployment's public origin (reverse-proxied installs); absent for the
   * direct LAN shape, where the per-request Host plus the bound port stands in. */
  const publicOrigin = resolvePublicOrigin(process.env.ALIOTH_PUBLIC_ORIGIN, config.publicOrigin)
  /** 备案 number carried by every styled page footer. Config-only: the bundle
   * patch decides whether this carrier is one of the surfaces that shows it. */
  const icp = config.icp
  /** `sendAuthPage` bound to this deployment's filing number — the eight page
   * responses must all carry it, so they go through one binding. */
  const sendPage = (
    response: ServerResponse,
    status: number,
    title: string,
    body: string,
    headers?: Record<string, string | string[]>,
  ): void => sendAuthPage(response, status, title, body, headers, icp)
  /** Cookies go Secure whenever the deployment names an https public origin. */
  const cookieSecure = publicOrigin?.startsWith('https') ?? false
  /** 登录/注册限流（在线 B/S 的最低暴力破解防线；内存态、有界）。 */
  const throttle = new LoginThrottle()
  /** C6 审计缝：认证事件进 billing 的 append-only 账本（缺席即跳过，不打断认证流）。 */
  const auditFor = (actor: string, event: string, target?: string, evidence?: string): void => {
    void auditOf(ctx)?.(actor, event, target, evidence).catch(error => {
      ctx.logger.warn(`auth-web-alioth: audit write failed (${event}): ${String(error)}`)
    })
  }
  /** 浏览器表单状态变更的同源校验（SameSite=Lax 之上的第二道 CSRF 防线）。 */
  const sameOriginPost = (request: IncomingMessage): boolean => {
    const originHeader = request.headers.origin
    const hostHeader = request.headers.host
    if (!isFormPost(request) || originHeader === undefined || hostHeader === undefined) return true
    return originHeader === `http://${hostHeader}` || originHeader === `https://${hostHeader}`
  }
  /** 登录页的 SSO 入口（identity adapter 为 OIDC 时出现）。 */
  const ssoHref = (): string => {
    const auth = ctx.get('aliothAuth') as { authMode?: () => 'local' | 'oidc' } | undefined
    return auth?.authMode?.() === 'oidc' ? '/api/auth/oidc/start' : ''
  }
  /** GUI origin once the webServer carrier mounts (set by the inject callback
   * below); the standalone success page links across origins with it —
   * cookies are per-origin, so a same-origin "/" link would silently keep
   * the visitor unauthenticated on the GUI. */
  let guiOrigin: string | undefined
  const workspaceHref = (): string => publicOrigin ?? guiOrigin ?? '/'
  /**
   * The agent-console (SPA) URL for one request's origin: the launch token
   * that admits a browser through the device wall is minted by the
   * authentication-token plugin (0.2.2-rc.3 moved it off the connection
   * service) and reached through the `webserver/entry-url` emit — the same
   * seam the harness console URL printed at boot comes from. Absent
   * webServer (non-web tree) or a failed derivation falls back to the
   * Alioth workspace page.
   */
  const portalUrl = (request: IncomingMessage): string | undefined => {
    const webServer = (ctx.get as (name: string) => unknown).call(ctx, 'webServer')
    if (typeof webServer !== 'object' || webServer === null) return undefined
    let origin: string | undefined = publicOrigin
    if (origin === undefined) {
      const host = request.headers.host
      if (typeof host !== 'string' || host === '') return undefined
      // Reverse proxies may strip the port from Host ($host); the browser
      // must land on the real origin, so re-attach the bound port unless the
      // Host already carries one (or is a bracketed IPv6 literal).
      const authority = host.includes(':')
        ? host
        : `${host}:${new URL(guiOrigin ?? 'http://127.0.0.1:3100').port}`
      origin = `http://${authority}`
    }
    try {
      const entries: PortalEntryUrl[] = []
      ;(ctx.emit as (thisArg: object, name: string, baseUrl: string, entries: PortalEntryUrl[]) => void)(
        webServer, 'webserver/entry-url', origin, entries,
      )
      return entries.find(entry => entry.open)?.url ?? entries[0]?.url
    } catch {
      return undefined
    }
  }
  /** Landing capability lookup at request/tap time (optional provider). */
  const landing = (): LandingLike | undefined => {
    const value = (ctx.get as (name: string) => unknown).call(ctx, 'aliothLanding')
    if (typeof value !== 'object' || value === null) {
      return undefined
    }
    const candidate = value as Record<string, unknown>
    return typeof candidate.path === 'string' && typeof candidate.html === 'string'
      ? value as LandingLike
      : undefined
  }

  /** Shared auth API surface — the standalone server and the webServer
   * prefix mount both route here. Owns every /api/auth/* path.
   * @param sameOrigin - true when mounted on the GUI origin itself (webGate):
   * cookies land on the caller's origin, so form logins/registers answer a
   * same-origin 302 to the workspace instead of the cross-origin token
   * handoff page (whose GUI target cannot be derived from the bind host —
   * behind a LAN gateway the bind address is loopback and unreachable). */
  const handleAuthApi = async (request: IncomingMessage, response: ServerResponse, sameOrigin = false): Promise<void> => {
    const url = new URL(request.url ?? '/', 'http://localhost')
    // 浏览器表单状态变更必须同源（第二道 CSRF 防线；无 Origin 的 JSON 客户端不受影响）。
    if (request.method === 'POST' && !sameOriginPost(request)) {
      sendJson(response, 403, { error: 'origin mismatch' })
      return
    }
    if (request.method === 'POST' && url.pathname === '/api/auth/register') {
      const body = await readBody(request)
      const username = typeof body.username === 'string' ? body.username : ''
      const password = typeof body.password === 'string' ? body.password : ''
      const throttleKey = `${clientKeyOf(request)}\u0000${username}`
      if (throttle.blocked(throttleKey)) {
        const message = `尝试过于频繁，请 ${Math.ceil(5)} 分钟后再试`
        if (isFormPost(request)) {
          sendPage(response, 429, '注册', registerForm(message))
        } else {
          sendJson(response, 429, { error: message })
        }
        return
      }
      if (isFormPost(request)) {
        try {
          const result = await auth().register(username, password)
          throttle.reset(throttleKey)
          auditFor(username, 'auth.register', `user:${username}`, '')
          if (sameOrigin) {
            response.writeHead(302, {
              location: portalUrl(request) ?? '/workspace',
              'set-cookie': authCookies(result.token, username, ttlSeconds, cookieSecure),
            })
            response.end()
          } else {
            sendPage(response, 201, '注册', successBody('注册', result.token, result.namespace, workspaceHref()),
              { 'set-cookie': authCookies(result.token, username, ttlSeconds, cookieSecure) })
          }
        } catch (error) {
          throttle.failure(throttleKey)
          sendPage(response, 400, '注册', registerForm(friendlyError(error, 'register')))
        }
        return
      }
      try {
        const result = await auth().register(username, password)
        throttle.reset(throttleKey)
        auditFor(username, 'auth.register', `user:${username}`, '')
        sendJson(response, 201, result, { 'set-cookie': authCookies(result.token, username, ttlSeconds, cookieSecure) })
      } catch (error) {
        throttle.failure(throttleKey)
        sendJson(response, 400, { error: error instanceof Error ? error.message : String(error) })
      }
      return
    }
    if (request.method === 'POST' && url.pathname === '/api/auth/login') {
      const body = await readBody(request)
      const username = typeof body.username === 'string' ? body.username : ''
      const password = typeof body.password === 'string' ? body.password : ''
      const throttleKey = `${clientKeyOf(request)}\u0000${username}`
      if (throttle.blocked(throttleKey)) {
        const message = '登录尝试过于频繁，请几分钟后再试'
        if (isFormPost(request)) {
          sendPage(response, 429, '登录', loginForm(message, ssoHref()))
        } else {
          sendJson(response, 429, { error: message })
        }
        return
      }
      const loginFlow = async (): Promise<{ token: string; namespace: string; role: 'admin' | 'user' }> => {
        try {
          const result = await auth().login(username, password)
          throttle.reset(throttleKey)
          return result
        } catch (error) {
          throttle.failure(throttleKey)
          auditFor(`anonymous:${clientKeyOf(request)}`, 'auth.login-failed', `user:${username}`, '')
          throw error
        }
      }
      if (isFormPost(request)) {
        try {
          const result = await loginFlow()
          auditFor(username, 'auth.login', `user:${username}`, '')
          if (sameOrigin) {
            response.writeHead(302, {
              location: portalUrl(request) ?? '/workspace',
              'set-cookie': authCookies(result.token, username, ttlSeconds, cookieSecure),
            })
            response.end()
          } else {
            sendPage(response, 200, '登录', successBody('登录', result.token, result.namespace, workspaceHref()),
              { 'set-cookie': authCookies(result.token, username, ttlSeconds, cookieSecure) })
          }
        } catch (error) {
          sendPage(response, 401, '登录', loginForm(friendlyError(error, 'login'), ssoHref()))
        }
        return
      }
      try {
        const result = await loginFlow()
        auditFor(username, 'auth.login', `user:${username}`, '')
        sendJson(response, 200, result, { 'set-cookie': authCookies(result.token, username, ttlSeconds, cookieSecure) })
      } catch (error) {
        sendJson(response, 401, { error: error instanceof Error ? error.message : String(error) })
      }
      return
    }
    // ── C3 身份缝的 OIDC 入口（authMode=oidc 时由登录页链到这里） ──────────
    if (request.method === 'GET' && url.pathname === '/api/auth/oidc/start') {
      try {
        const state = randomBytes(16).toString('hex')
        const authorizeUrl = await auth().oidcAuthorizeUrl(state)
        response.writeHead(302, { location: authorizeUrl })
      } catch (error) {
        sendJson(response, 503, { error: error instanceof Error ? error.message : String(error) })
      }
      response.end()
      return
    }
    if (request.method === 'GET' && url.pathname === '/api/auth/oidc/callback') {
      const code = url.searchParams.get('code') ?? ''
      const state = url.searchParams.get('state') ?? ''
      try {
        const result = await auth().oidcExchange(code, state)
        auditFor(result.namespace, 'auth.oidc-login', `user:${result.namespace}`, '')
        const cookies = authCookies(result.token, result.namespace.replace(/^U-/, ''), ttlSeconds, cookieSecure)
        if (sameOrigin) {
          response.writeHead(302, { location: portalUrl(request) ?? '/workspace', 'set-cookie': cookies })
        } else {
          response.writeHead(302, { location: workspaceHref(), 'set-cookie': cookies })
        }
        response.end()
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error)
        sendPage(response, 401, '登录', loginForm(`统一身份登录失败：${message}`, ssoHref()))
      }
      return
    }
    // ── BYOK：登录用户存取自己的模型 API key（部署未启用 → fail-closed 400） ─
    if (request.method === 'POST' && url.pathname === '/api/auth/apikey') {
      const user = await auth().userForToken(bearerToken(request) ?? cookieToken(request))
      if (user === null) {
        sendJson(response, 401, { error: 'unauthorized' })
        return
      }
      const body = await readBody(request)
      const apiKey = typeof body.key === 'string' ? body.key : null
      try {
        await auth().setApiKey(bearerToken(request) ?? cookieToken(request) ?? '', apiKey)
        auditFor(user.id, 'auth.apikey-set', `user:${user.username}`, apiKey === null || apiKey === '' ? 'cleared' : 'stored')
        sendJson(response, 204, null)
      } catch (error) {
        sendJson(response, 400, { error: error instanceof Error ? error.message : String(error) })
      }
      return
    }
    if (request.method === 'POST' && url.pathname === '/api/auth/logout') {
      const token = bearerToken(request) ?? cookieToken(request)
      const user = await auth().userForToken(token)
      await auth().logout(token)
      if (user !== null) {
        auditFor(user.id, 'auth.logout', `user:${user.username}`, '')
      }
      sendJson(response, 204, null, { 'set-cookie': CLEAR_COOKIES })
      return
    }
    if (request.method === 'GET' && url.pathname === '/api/auth/me') {
      const user = await auth().userForToken(bearerToken(request) ?? cookieToken(request))
      if (user === null) {
        sendJson(response, 401, { error: 'unauthorized' })
        return
      }
      sendJson(response, 200, { ...user, workspaceMode: auth().workspaceMode(), authMode: auth().authMode() })
      return
    }
    // Portal into the agent console: the Alioth surfaces (workspace page,
    // landing) link here; the redirect carries the process launch token so
    // the SPA device wall admits this browser in one hop.
    if (request.method === 'GET' && url.pathname === '/api/auth/portal') {
      const user = await auth().userForToken(bearerToken(request) ?? cookieToken(request))
      if (user === null) {
        response.writeHead(302, { location: '/login' })
        response.end()
        return
      }
      const portal = portalUrl(request)
      response.writeHead(302, { location: portal ?? '/workspace' })
      response.end()
      return
    }
    // Workspace browser: the mode decides the presentation — 'unlimited'
    // opens the 工作区 list (custom workspaces, every namespace with paths);
    // 'standard' is fixed to the user's own namespace shown as 应用.
    if (request.method === 'GET' && url.pathname === '/api/workspace') {
      const user = await auth().userForToken(bearerToken(request) ?? cookieToken(request))
      if (user === null) {
        sendJson(response, 401, { error: 'unauthorized' })
        return
      }
      sendJson(response, 200, await auth().workspaces({ namespace: user.namespace, role: user.role }))
      return
    }
    // Create a custom workspace (unlimited mode only): browser form posts get
    // a 302 back to /workspace, JSON clients get the created workspace view.
    if (request.method === 'POST' && url.pathname === '/api/workspace') {
      const user = await auth().userForToken(bearerToken(request) ?? cookieToken(request))
      if (user === null) {
        sendJson(response, 401, { error: 'unauthorized' })
        return
      }
      const body = await readBody(request)
      const namespace = typeof body.namespace === 'string' ? body.namespace : ''
      if (isFormPost(request)) {
        try {
          await auth().createWorkspace(namespace)
          response.writeHead(302, { location: '/workspace' })
          response.end()
        } catch (error) {
          response.writeHead(302, {
            location: `/workspace?error=${encodeURIComponent(error instanceof Error ? error.message : String(error))}`,
          })
          response.end()
        }
        return
      }
      try {
        const created = await auth().createWorkspace(namespace)
        sendJson(response, 201, created)
      } catch (error) {
        sendJson(response, 400, { error: error instanceof Error ? error.message : String(error) })
      }
      return
    }
    // App workspaces (应用) inside the caller's own namespace: create one, or
    // rename one in place. The namespace comes from the session — never from
    // the request body — and the service accepts a single path segment, so no
    // caller can address, create, or move a workspace outside its own Apps/
    // level (工作区可改名，但不能层级移动). Distinct from `/api/workspace/*`,
    // which is the harness client-connection RPC namespace on this origin.
    if (request.method === 'POST'
      && (url.pathname === '/api/alioth/apps' || url.pathname === '/api/alioth/apps/rename')) {
      const user = await auth().userForToken(bearerToken(request) ?? cookieToken(request))
      if (user === null) {
        sendJson(response, 401, { error: 'unauthorized' })
        return
      }
      const body = await readBody(request)
      const renaming = url.pathname.endsWith('/rename')
      const from = typeof body.from === 'string' ? body.from : ''
      const name = renaming
        ? (typeof body.to === 'string' ? body.to : '')
        : (typeof body.name === 'string' ? body.name : '')
      const mutate = async (): Promise<{ code: string; name: string }> => renaming
        ? await auth().renameApp(user.namespace, from, name)
        : await auth().createApp(user.namespace, name)
      if (isFormPost(request)) {
        try {
          await mutate()
          response.writeHead(302, { location: '/workspace' })
        } catch (error) {
          response.writeHead(302, {
            location: `/workspace?error=${encodeURIComponent(error instanceof Error ? error.message : String(error))}`,
          })
        }
        response.end()
        return
      }
      try {
        sendJson(response, renaming ? 200 : 201, await mutate())
      } catch (error) {
        sendJson(response, 400, { error: error instanceof Error ? error.message : String(error) })
      }
      return
    }
    // Read-only app status for the console's Alioth right-Sidebar tab: artifact
    // contract health, the AppAgent run position, pending gates, and the last
    // closure verdict. The session id comes from the caller, the app workspace
    // from the harness workspace registry, and the namespace check against the
    // caller's own identity is what authorises the read (a session outside the
    // caller's namespace is refused, not reported).
    if (request.method === 'GET' && url.pathname === '/api/alioth/app-status') {
      const user = await auth().userForToken(bearerToken(request) ?? cookieToken(request))
      if (user === null) {
        sendJson(response, 401, { error: 'unauthorized' })
        return
      }
      const sessionId = url.searchParams.get('sessionId') ?? ''
      const app = auth().appForSession(sessionId)
      if (app === null) {
        sendJson(response, 200, { ok: true, app: null, reason: 'no-app-workspace' })
        return
      }
      if (app.namespace !== user.namespace) {
        sendJson(response, 403, { error: 'forbidden' })
        return
      }
      try {
        sendJson(response, 200, await buildAppStatus(app, dataRootOf(ctx), await modelInfoOf(ctx)))
      } catch (error) {
        sendJson(response, 500, { error: error instanceof Error ? error.message : String(error) })
      }
      return
    }

    // The 原型 tab's listing: what the console may show of this app's
    // prototypes. Same authorisation as app-status (session → app workspace by
    // the harness registry, then the caller's own namespace), and every entry
    // carries the authorised `/preview/…` URL it can be opened through.
    if (request.method === 'GET' && url.pathname === '/api/alioth/prototypes') {
      const user = await auth().userForToken(bearerToken(request) ?? cookieToken(request))
      if (user === null) {
        sendJson(response, 401, { error: 'unauthorized' })
        return
      }
      const sessionId = url.searchParams.get('sessionId') ?? ''
      const app = auth().appForSession(sessionId)
      if (app === null) {
        sendJson(response, 200, { ok: true, app: null, reason: 'no-app-workspace', entries: [] })
        return
      }
      if (app.namespace !== user.namespace) {
        sendJson(response, 403, { error: 'forbidden' })
        return
      }
      try {
        const entries = await listPrototypes({
          preProcRoot: preProcRoot(config),
          namespace: app.namespace,
          appCode: app.code,
        })
        sendJson(response, 200, {
          ok: true,
          app: { namespace: app.namespace, code: app.code },
          entries: entries.map(entry => ({ ...entry, url: prototypeUrl(entry.rel) })),
        })
      } catch (error) {
        sendJson(response, 500, { error: error instanceof Error ? error.message : String(error) })
      }
      return
    }

    // Source download, step one: authorise and hand out a short-lived link. The
    // entitlement (subscription period) is the first clock; the link TTL is the
    // second. Refusals are explicit so the console can point at 订阅.
    if (request.method === 'POST' && url.pathname === '/api/alioth/source/request') {
      const user = await auth().userForToken(bearerToken(request) ?? cookieToken(request))
      if (user === null) {
        sendJson(response, 401, { error: 'unauthorized' })
        return
      }
      const body = await readBody(request)
      const sessionId = typeof body.sessionId === 'string' ? body.sessionId : ''
      const app = auth().appForSession(sessionId)
      if (app === null) {
        sendJson(response, 404, { error: 'no-app-workspace' })
        return
      }
      if (app.namespace !== user.namespace) {
        sendJson(response, 403, { error: 'forbidden' })
        return
      }
      const entitlement = await sourceAccessOf(ctx, user.id)
      if (!entitlement.entitled) {
        sendJson(response, 402, {
          error: 'not-entitled',
          reason: entitlement.reason,
          until: entitlement.until,
          licenseUrl: '/usercenter/subscription',
        })
        return
      }
      const ttlSeconds = config.sourceLinkTtlSeconds ?? 15 * 60
      const expiresAt = Math.floor(Date.now() / 1000) + ttlSeconds
      const token = signSourceLink(await signingKey(ctx), {
        namespace: app.namespace,
        app: app.code,
        userId: user.id,
        expiresAt,
      })
      sendJson(response, 200, {
        ok: true,
        url: `/api/alioth/source/download?token=${encodeURIComponent(token)}`,
        expiresAt: new Date(expiresAt * 1000).toISOString(),
        until: entitlement.until,
      })
      return
    }

    // Source download, step two: redeem a link. Signature, expiry and account
    // binding all hold before a single byte is read, and the entitlement is
    // re-checked so a link issued inside a paid period cannot outlive it.
    if (request.method === 'GET' && url.pathname === '/api/alioth/source/download') {
      const user = await auth().userForToken(bearerToken(request) ?? cookieToken(request))
      if (user === null) {
        sendJson(response, 401, { error: 'unauthorized' })
        return
      }
      const token = url.searchParams.get('token') ?? ''
      const check = verifySourceLink(await signingKey(ctx), token, Math.floor(Date.now() / 1000))
      if (!check.ok) {
        sendJson(response, 403, { error: `link-${check.reason}` })
        return
      }
      if (check.payload.userId !== user.id) {
        sendJson(response, 403, { error: 'link-account' })
        return
      }
      if (user.role !== 'admin' && check.payload.namespace !== user.namespace) {
        sendJson(response, 403, { error: 'forbidden' })
        return
      }
      const entitlement = await sourceAccessOf(ctx, user.id)
      if (!entitlement.entitled) {
        sendJson(response, 402, {
          error: 'not-entitled',
          reason: entitlement.reason,
          until: entitlement.until,
          licenseUrl: '/usercenter/subscription',
        })
        return
      }
      const appDir = path.join(preProcRoot(config), check.payload.namespace, 'Apps', check.payload.app)
      if (!await stat(appDir).then(info => info.isDirectory(), () => false)) {
        sendJson(response, 404, { error: 'not found' })
        return
      }
      try {
        const modelExtras = await collectModelRequestPackageExtras(appDir, resolveProvenanceDataRoot(ctx))
        const pkg = await collectSourcePackage(appDir, check.payload.app, undefined, modelExtras.extras)
        const archive = zipStore(pkg.entries)
        const audit = {
          ts: new Date().toISOString(),
          userId: user.id,
          username: user.username,
          namespace: check.payload.namespace,
          app: check.payload.app,
          bytes: pkg.bytes,
          files: pkg.entries.length,
          linkExpiresAt: new Date(check.payload.expiresAt * 1000).toISOString(),
        }
        await appendSourceDownloadAudit(downloadAuditFile(ctx), audit).catch(error => {
          // The download is already paid for: a failed audit write is reported,
          // never turned into a failed download.
          ctx.logger.warn(`auth-web-alioth: source-download audit write failed: ${String(error)}`)
        })
        response.writeHead(200, {
          'content-type': 'application/zip',
          'content-disposition': `attachment; filename="${check.payload.app}-source.zip"`,
          'content-length': String(archive.byteLength),
          'cache-control': 'no-store',
        })
        response.end(Buffer.from(archive))
      } catch (error) {
        if (error instanceof SourcePackageTooLargeError) {
          sendJson(response, 413, { error: 'package-too-large', bytes: error.bytes, limit: error.limit })
          return
        }
        sendJson(response, 500, { error: error instanceof Error ? error.message : String(error) })
      }
      return
    }

    // Cross-origin SSO handoff: the standalone (:3900) success page
    // auto-POSTs the fresh token here so the GUI origin gets its own
    // cookies — cookies are per-origin, a bare cross-origin link would
    // silently land the visitor back on the landing page.
    if (request.method === 'POST' && url.pathname === '/api/auth/accept') {
      const body = await readBody(request)
      const token = typeof body.token === 'string' ? body.token : ''
      const user = await auth().userForToken(token)
      if (user === null) {
        response.writeHead(302, { location: '/login' })
        response.end()
        return
      }
      response.writeHead(302, {
        location: portalUrl(request) ?? '/workspace',
        'set-cookie': authCookies(token, user.username, ttlSeconds, cookieSecure),
      })
      response.end()
      return
    }
    // Bind a freshly created agent session to the caller (the web gate
    // script calls this after every sessions.create; the harness API is
    // in-process, so session binding is the only identity carrier). Identity:
    // explicit token (API clients) or the same-origin session cookie.
    if (request.method === 'POST' && url.pathname === '/api/auth/bind') {
      const body = await readBody(request)
      const token = typeof body.token === 'string' && body.token !== '' ? body.token : (bearerToken(request) ?? cookieToken(request) ?? '')
      const sessionId = typeof body.sessionId === 'string' ? body.sessionId : ''
      const user = await auth().userForToken(token)
      if (user === null || sessionId === '') {
        sendJson(response, 401, { error: 'unauthorized' })
        return
      }
      await auth().bind(token, sessionId)
      sendJson(response, 204, null)
      return
    }
    sendJson(response, 404, { error: 'not found' })
  }


/** Prototype builds across the workspaces visible to this user. */
async function listVisiblePrototypes(
  namespaces: readonly string[],
): Promise<{ namespace: string; app: string; href: string; file: string; size: number }[]> {
  const all: { namespace: string; app: string; href: string; file: string; size: number }[] = []
  for (const ns of namespaces) {
    // The builds live under `<contentRoot>/Pre-Proc/<ns>/Prototypes/...`, which
    // is exactly what the `/preview/Pre-Proc/...` hrefs resolve to — listing
    // from dirname(contentRoot) found nothing.
    for (const build of await listPrototypeBuilds(preProcRoot(config), ns)) {
      all.push(build)
    }
  }
  return all
}

  // ── standalone HTTP server ────────────────────────────────────────────
  const server = createServer(async (request, response) => {
    const url = new URL(request.url ?? '/', 'http://localhost')
    try {
      if (request.method === 'GET' && url.pathname === '/') {
        const l = landing()
        if (l !== undefined) {
          response.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-cache' })
          response.end(l.html)
        } else {
          response.writeHead(302, { location: '/login' })
          response.end()
        }
        return
      }
      if (request.method === 'GET' && url.pathname === '/login') {
        sendPage(response, 200, '登录', loginForm('', ssoHref()))
        return
      }
      if (request.method === 'GET' && url.pathname === '/register') {
        sendPage(response, 200, '注册', registerForm(''))
        return
      }
      if (request.method === 'GET' && url.pathname === '/workspace') {
        const user = await auth().userForToken(bearerToken(request) ?? cookieToken(request))
        if (user === null) {
          response.writeHead(302, { location: '/login' })
          response.end()
          return
        }
        const list = await auth().workspaces({ namespace: user.namespace, role: user.role })
        const prototypes = await listVisiblePrototypes(list.workspaces.map(ws => ws.namespace))
        sendWorkspacePage(response, list.mode, user.namespace, list.workspaces, url.searchParams.get('error') ?? '', prototypes)
        return
      }
      if (url.pathname === '/api/auth' || url.pathname.startsWith('/api/auth/')
        || url.pathname === '/api/alioth' || url.pathname.startsWith('/api/alioth/')
        || url.pathname === '/api/workspace' || url.pathname.startsWith('/api/workspace/')) {
        await handleAuthApi(request, response)
        return
      }
      if (request.method === 'GET' && url.pathname.startsWith('/preview/')) {
        await handlePreview(request, response, previewContentRoot(config), auth())
        return
      }
      sendJson(response, 404, { error: 'not found' })
    } catch (error) {
      sendJson(response, 400, { error: error instanceof Error ? error.message : String(error) })
    }
  })

  server.once('error', error => {
    ctx.logger.error(`auth-web-alioth: HTTP server failed: ${error instanceof Error ? error.message : String(error)}`)
  })
  server.listen(config.port)
  ctx.logger.info(`auth-web-alioth: B/S auth API on :${config.port}`)

  ctx.effect(() => () => {
    server.close()
  })

  // ── web gate: same-origin auth surface on the harness webServer ────────
  // Web profile only: /login, /register, prefix /api/auth/* mount on the GUI
  // origin (longest-prefix-wins over the client-connection /api route), and
  // the index gate script bounces unauthenticated visitors to the landing
  // page. webServer is a Service that may not be visible at apply() time —
  // defer through ctx.inject like the harness's own carrier plugins do.
  if (config.webGate !== false) {
    const inject = ctx.inject as (deps: string[], cb: (webCtx: Context) => void) => void
    inject.call(ctx, ['webServer'], webCtx => {
      const web = asWebServer((webCtx.get as (name: string) => unknown).call(webCtx, 'webServer'))
      if (web === undefined) {
        ctx.logger.warn('auth-web-alioth: webServer present but shape mismatch — web gate not mounted')
        return
      }
      // Host-login account for the connection boundary: the HttpOnly session
      // cookie resolves to the account's namespace, so host-side surfaces
      // (the workspace picker's browse backend) confine every browser to its
      // own U-<user> namespace — strict per-account isolation without client
      // participation. The connection service provides asynchronously (its
      // apply awaits credential setup), so registration retries until the
      // service is reachable instead of depending on inject ordering. The
      // retry never blocks the rest of this callback (web gate routes keep
      // registering even in trees without the connection service).
      const registerAccountResolver = (): void => {
        let timer: NodeJS.Timeout | undefined
        const tryRegister = (): boolean => {
          const connection = asConnection((webCtx.get as (name: string) => unknown).call(webCtx, 'connection'))
          if (connection?.registerAccountResolver === undefined) return false
          const dispose = connection.registerAccountResolver(async headers => {
            const token = tokenFromCookieHeader(headers.cookie)
            if (token === null) return null
            const user = await auth().userForToken(token)
            return user?.namespace ?? null
          })
          webCtx.effect(() => {
            clearTimeout(timer)
            return dispose
          }, 'auth-web-alioth: connection account resolver')
          return true
        }
        const deadline = Date.now() + 30_000
        const attempt = (): void => {
          if (tryRegister() || Date.now() > deadline) return
          timer = setTimeout(attempt, 200)
        }
        if (!tryRegister()) timer = setTimeout(attempt, 200)
      }
      registerAccountResolver()
      // All routes below carry auth:'anonymous' — admission at the webserver
      // layer must not demand a harness peer (launch token); the product's
      // own cookie gate runs inside the handlers (see WebServerLike.auth).
      webCtx.effect(() => web.register({
        kind: 'exact',
        path: '/login',
        auth: 'anonymous',
        handler: (_request, res) => {
          sendPage(res, 200, '登录', loginForm('', ssoHref()))
        },
      }))
      webCtx.effect(() => web.register({
        kind: 'exact',
        path: '/register',
        auth: 'anonymous',
        handler: (_request, res) => {
          sendPage(res, 200, '注册', registerForm(''))
        },
      }))
      webCtx.effect(() => web.register({
        kind: 'exact',
        path: '/workspace',
        auth: 'anonymous',
        handler: async (req, res) => {
          const user = await auth().userForToken(bearerToken(req) ?? cookieToken(req))
          if (user === null) {
            res.writeHead(302, { location: '/login' })
            res.end()
            return
          }
          const list = await auth().workspaces({ namespace: user.namespace, role: user.role })
          const error = new URL(req.url ?? '/', 'http://localhost').searchParams.get('error') ?? ''
          const prototypes = await listVisiblePrototypes(list.workspaces.map(ws => ws.namespace))
          sendWorkspacePage(res, list.mode, user.namespace, list.workspaces, error, prototypes)
        },
      }))
      webCtx.effect(() => web.register({
        kind: 'prefix',
        path: '/api/auth',
        auth: 'anonymous',
        handler: async (req, res) => {
          // Mounted on the GUI origin: form auth answers a same-origin 302.
          await handleAuthApi(req, res, true)
        },
      }))
      // Exact only: a prefix here would shadow the harness client-connection
      // /api route (longest-prefix-wins), swallowing its workspace RPC
      // namespace (`/api/workspace/create`, `/api/workspace/list`, ...) with
      // 404s. The Alioth workspace API is exactly GET|POST /api/workspace;
      // sub-paths belong to the harness.
      webCtx.effect(() => web.register({
        kind: 'exact',
        path: '/api/workspace',
        auth: 'anonymous',
        handler: async (req, res) => {
          await handleAuthApi(req, res)
        },
      }))
      // Our own app-workspace API (create / rename). A distinct prefix on
      // purpose: `/api/workspace/*` is the harness client-connection RPC
      // namespace on this origin, and longest-prefix-wins would otherwise
      // trade one for the other.
      webCtx.effect(() => web.register({
        kind: 'prefix',
        path: '/api/alioth',
        auth: 'anonymous',
        handler: async (req, res) => {
          await handleAuthApi(req, res)
        },
      }))
      webCtx.effect(() => web.register({
        kind: 'prefix',
        path: '/preview',
        auth: 'anonymous',
        handler: async (req, res) => {
          await handlePreview(req, res, previewContentRoot(config), auth())
        },
      }))
      // The gate target resolves per tap: landing plugin when present,
      // otherwise the login page (no-landing compositions stay functional).
      webCtx.effect(() => web.tapIndex(html => {
        const target = landing()?.path ?? '/login'
        return html.includes('</head>') ? html.replace('</head>', `${gateScript(target, preProcRoot(config))}</head>`) : html
      }))
      // SPA index fallback is `auth: 'required'` at the harness layer; catch
      // cookie-less browser hits on / in the request waterfall so they 302 to
      // /login (or re-mint the launch-token portal) instead of bare 401.
      webCtx.effect(() => {
        mountIndexEntryGate(webCtx, {
          userForRequest: async req => await auth().userForToken(bearerToken(req) ?? cookieToken(req)),
          portalUrl,
        })
        return () => {}
      })
      if (typeof web.port === 'number') {
        guiOrigin = `http://${typeof web.host === 'string' ? web.host : '127.0.0.1'}:${web.port}`
      }
      ctx.logger.info('auth-web-alioth: web gate mounted on webServer (login/register + /api/auth/* + index gate)')
    })
  }
}
