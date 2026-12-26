//! OpenAPI 3.0 文档生成逻辑（openapi-external-access）——内容**抽取/组装单一实现**。
//!
//! 从 `Pre-Proc/{namespace}/Sources/Apps/Services/*/service.json` 半自动生成
//! OAS3 文档，产物 `Pre-Proc/{namespace}/openapi.json`（写入归 CLI 壳
//! `scripts/openapi-generate.ts`；门禁 `scripts/check/check-openapi-doc-drift.ts`
//! 与本模块同 import 重生成比对——MUST NOT 存在第二份抽取/组装逻辑）。
//!
//! **序列化单源 = alioth-gen `generator::api::render`**（`renderDocument`：本模块把文档编码为
//! 有序 IR，Rust 侧渲染为 `JSON.stringify(doc, null, 2) + '\n'` 的逐字节等价文本）。
//! MUST NOT 在本模块或 CLI 内再写 `JSON.stringify` 落盘——键序是产物内容的一部分
//! （`paths`/`tags` 按 service.json 声明序，非字典序）。
//!
//! 端点约定（对齐 Gateway service_registry）：
//!   GET    /api/service/{service}/{entity}            → 列表（read:{entity} scope）
//!   POST   /api/service/{service}/{entity}            → 创建（create:{entity}）
//!   GET    /api/service/{service}/{entity}/{id}       → 单条（read:{entity}）
//!   PUT    /api/service/{service}/{entity}/{id}       → 更新（update:{entity}）
//!   DELETE /api/service/{service}/{entity}/{id}       → 删除（delete:{entity}）
//!
//! 每个操作标注 OAuth2 security scheme 与所需 scope（PEP scope 强制对齐：
//! `read:{entity}` / `create:{entity}` / `update:{entity}` / `delete:{entity}`）。

import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { toOrderedJson } from "./ojson";
import { renderOrderedIr } from "./openapi-render";
import { gatewaySourcesKindDir } from "./preproc-layout.mjs";

/// 仓库根（相对本模块位置；MUST NOT 依赖调用方 cwd）。
/// `scripts/lib/` 上溯两级 = 仓根（平台仓；ns 仓档位下由调用方显式传 `root`）。
export const REPO_ROOT = resolve(import.meta.dirname, "..", "..");

/// 动作清单条目契约（openapi-actions.json items；direction 见 fix-wz-openapi-actions-drift）。
/// `scope` 字段**已退役**：inbound 动作的 scope 由生成器按 PEP 同规则推导
/// （`method_to_action(method)` × 路径首段实体名下划线化，对齐 `pep/middleware.rs`
/// 的 `parts[2].replace('-', '_')`）——清单不再自持第二份 scope 推导。
export type ActionItem = {
  path?: string;
  direction?: "inbound" | "outbound";
  method?: string;
  summary?: string;
  operationId?: string;
  entity?: string;
  parameters?: unknown[];
  requestBody?: unknown;
  externalBase?: string;
  trigger?: string;
  /**
   * 出向条目（`direction: "outbound"`）的 provider 派发键——**必填**。
   *
   * 取值 = `Ext-adapter/<ext>` 目录代号 = `OutboundProvider::provider_id()` =
   * `isahl_auth.outbound_client.provider`（单一代号，禁第二份映射表）。缺省时生成
   * **fail-closed**（`OpenapiDocError`）；`provider` 原样进入产物 `x-outbound-contracts`。
   *
   * 规约：`openspec/specs/openapi-external-access :: oas3-outbound-contract-provider-binding`；
   * 跨面连通性（适配器 / L-MAP / 契约）由门禁 `check-provider-code-alignment` 判定。
   */
  provider?: string;
};

type ActionEntry = { service: string; items: ActionItem[] };

/** 产物文档（写盘形态 = `JSON.stringify(doc, null, 2) + '\n'`，门禁逐字节比对同源）。 */
export interface OpenapiDoc {
  openapi: string;
  info: { title: string; version: string; description: string };
  servers: Array<{ url: string }>;
  tags: Array<{ name: string }>;
  paths: Record<string, unknown>;
  "x-outbound-contracts"?: ActionItem[];
  components: Record<string, unknown>;
}

/**
 * 生成器判定失败（fail-closed）：CLI 壳打印 `message` 后 exit 1；
 * 门禁把它收敛为一条违规（不 exit 整个门禁进程）。
 */
export class OpenapiDocError extends Error {}

export interface GenerateOptions {
  /** 仓库根覆盖（自测夹具 / ns 仓档位；缺省 = 本模块所在仓根）。 */
  root?: string;
}

/// 默认产物路径（CLI `--out` 缺省；门禁比对目标同源）。
export function defaultOutputPath(
  namespace: string,
  root: string = REPO_ROOT,
): string {
  return join(root, "Pre-Proc", namespace, "openapi.json");
}

/**
 * 渲染文档为落盘文本（**序列化单源** = alioth-gen `generator::api::render`）。
 *
 * 逐字节等价于 `JSON.stringify(doc, null, 2) + '\n'`，但键序由有序 IR 显式携带
 * （`paths`/`tags` 按 service.json 声明序）——MUST NOT 改回 JS 侧序列化。
 * 渲染器缺失 ⇒ `OpenapiRenderUnavailable`（fail-closed，CLI/门禁均以非零退出收敛）。
 */
export function renderDocument(doc: OpenapiDoc): string {
  return renderOrderedIr(toOrderedJson(doc));
}

// ═══════════════════════════════════════════════════════════════════════════
// MUST 出现在对应 service handler 源码的 `web::resource("…")` / `.route("…")`
// 参数中（字符串级匹配）。outbound 动作（WZ → 第三方）跳过校验。
// 漂移 → 抛错（fail-closed），杜绝幽灵路径静默入 OAS3 文档。
// ═══════════════════════════════════════════════════════════════════════════
function collectHandlerSource(
  root: string,
  ns: string,
  serviceId: string,
): string {
  return collectSourceTree(
    join(
      gatewaySourcesKindDir(root, ns, "Services"),
      serviceId,
      "backend",
      "src",
    ),
  );
}

/// 薄包装服务（backend/src 无路由注册，lib.rs 引用 Framework crate 的
/// configure_routes/register_service_routes）→ 跟随 Framework crate 源码提取。
/**
 * service 路由源码集合（单一来源，生成器与覆盖门禁同消费）：
 * service 自身 `backend/src` ∪ lib.rs 引用的 Framework 内核 crate 源码。
 *
 * MUST 同时纳入两者（**不得**因自身出现路由字面量而早退）：薄壳形态
 * `web::scope("/service/approval").configure(approval::configure_routes)` 的
 * 挂载字面量在自身 lib.rs、路由体在内核 crate —— 早退会只看到 scope 而丢掉全部端点
 * （实测 CT `approval` / `authority` 64 条路径归零）。
 */
export function collectServiceRouteSources(
  root: string,
  ns: string,
  serviceId: string,
): string[] {
  const own = collectHandlerSource(root, ns, serviceId);
  // 薄包装：lib.rs 引用 <crate>::configure_routes / register_service_routes
  const lib = join(
    gatewaySourcesKindDir(root, ns, "Services"),
    serviceId,
    "backend",
    "src",
    "lib.rs",
  );
  if (!existsSync(lib)) return [own];
  const libText = readFileSync(lib, "utf-8");
  // crate → 挂载面：aggregate（configure_routes/register_service_routes 内部不可静态展开 ⇒ 整 crate）
  // 或函数清单（`.configure(crate::mod::fn)` ⇒ 只取该函数体 + 同 crate 被调函数，
  // **不**取整模块/整 crate——否则壳未挂载的同模块其它函数（如
  // identity-org::handlers::crud::register_business_domain 的业务 CRUD）会被误记入文档，
  // 与运行期 404 冲突：2026-11-03 实测 isahl-db 文档多出 bill-checks 6 条）。
  const aggregateCrates = new Set<string>();
  const crateModules = new Map<string, { mod: string[]; fn: string }[]>();
  for (const m of libText.matchAll(
    /([a-z][a-z0-9_-]*)::(?:configure_routes|register_service_routes)/g,
  )) {
    aggregateCrates.add(m[1]);
  }
  for (const m of libText.matchAll(
    /\.configure\(\s*([a-z][a-z0-9_]*)::([A-Za-z0-9_:]+)\s*\)/g,
  )) {
    const crate = m[1];
    const segs = m[2].split("::");
    // 末段 = 函数名；其余 = 模块路径（空 = crate 根函数 ⇒ 回退整 crate，无法静态展开）
    const fn = segs[segs.length - 1];
    const modPath = segs.slice(0, -1);
    if (modPath.length === 0) {
      aggregateCrates.add(crate);
      continue;
    }
    const list = crateModules.get(crate) ?? [];
    list.push({ mod: modPath, fn });
    crateModules.set(crate, list);
  }
  const texts = [own];
  for (const c of new Set([...aggregateCrates, ...crateModules.keys()])) {
    // crate 名 → Framework/backend/<dir>（按 Cargo.toml [package].name 匹配）
    const fwRoot = join(root, "Framework", "backend");
    if (!existsSync(fwRoot)) continue;
    for (const dirName of readdirSync(fwRoot, { withFileTypes: true })) {
      if (!dirName.isDirectory()) continue;
      const cargoFile = join(fwRoot, dirName.name, "Cargo.toml");
      if (!existsSync(cargoFile)) continue;
      const cargoText = readFileSync(cargoFile, "utf-8");
      // crate 名连字符/下划线等价（Cargo `name = "identity-org"` ↔ Rust `identity_org::…`）
      const crateName = /name\s*=\s*"([^"]+)"/.exec(cargoText)?.[1];
      if (
        crateName !== undefined &&
        crateName.replace(/-/g, "_") === c.replace(/-/g, "_")
      ) {
        const srcDir = join(fwRoot, dirName.name, "src");
        const mods = crateModules.get(c);
        texts.push(
          aggregateCrates.has(c) || mods === undefined
            ? collectSourceTree(srcDir)
            : collectSourceTreeForFns(srcDir, mods),
        );
      }
    }
  }
  return texts;
}

/// 路由集合 = **字面量 ∪ 结构化全路径**（动作清单交叉校验消费：作用域包裹的声明路径
/// 也须可匹配；空串 = 服务根保留）。
function collectHandlerRoutes(
  root: string,
  ns: string,
  serviceId: string,
): Set<string> {
  const routes = new Set<string>();
  for (const text of collectServiceRouteSources(root, ns, serviceId)) {
    for (const r of extractRoutes(text)) routes.add(r);
    for (const e of extractRouteEntries(text)) {
      routes.add(e.path);
      if (!e.path.startsWith("/")) routes.add(`/${e.path}`);
    }
  }
  return routes;
}

/// 结构化路由条目（作用域感知）：service 自身 src ∪ 薄壳委托的 Framework 内核 src。
/// 实体 CRUD 判定与兜底路径生成的单一真相源（change `fix-openapi-doc-coverage`）。
/// ontology reference 端点抽取（`ontology_routes_with_reference`）：
/// `c, "/ontology", <lookup>, <allowlist>` + `[…表名字面量…].into_iter().map(String::from)`
/// ⇒ 每表两条 GET（`{base}/reference/{table}` / `…/{table}/{id}`）。
/// 宁缺勿滥：base/allowlist 任一不可静态解析即不产出（漏报由覆盖门禁点名）。
export function extractOntologyReferenceEntries(src: string): RouteEntry[] {
  const entries: RouteEntry[] = [];
  for (const m of src.matchAll(
    /ontology_routes_with_reference\(\s*[A-Za-z_][\w:]*\s*,\s*"([^"]+)"/g,
  )) {
    const base = m[1];
    // allowlist 数组字面量在调用点**之前**（let 绑定）——取调用点前最近的一个
    const prefix = src.slice(0, m.index ?? 0);
    const arr =
      /\[([^\[\]]*)\]\s*\.\s*into_iter\(\)\s*\.\s*map\(String::from\)/g.exec(
        prefix,
      );
    if (arr === null) continue;
    for (const t of arr[1].matchAll(/"([^"]+)"/g)) {
      const table = t[1];
      entries.push({ path: `${base}/reference/${table}`, methods: ["get"] });
      entries.push({
        path: `${base}/reference/${table}/{id}`,
        methods: ["get"],
      });
    }
  }
  return entries;
}

function collectHandlerRouteEntries(
  root: string,
  ns: string,
  serviceId: string,
): RouteEntry[] {
  const merged = new Map<string, Set<string>>();
  for (const text of collectServiceRouteSources(root, ns, serviceId)) {
    for (const e of extractRouteEntries(text)) {
      const key = normalizeRoutePath(e.path);
      const set = merged.get(key) ?? new Set<string>();
      for (const m of e.methods) set.add(m);
      merged.set(key, set);
    }
    for (const e of extractOntologyReferenceEntries(text)) {
      const key = normalizeRoutePath(e.path);
      const set = merged.get(key) ?? new Set<string>();
      for (const m of e.methods) set.add(m);
      merged.set(key, set);
    }
  }
  return [...merged.entries()].map(([path, methods]) => ({
    path,
    methods: [...methods],
  }));
}

/// 服务挂载前缀集合（**注册字面量自身**，非 serviceId）：条目路径携带的挂载段 ∪
/// `web::scope("/service/{x}")` / crud 工厂路径实参的挂载段。
/// 后者覆盖「scope 里只 `.configure(...)`、内层路由在别的文件」的形态
/// （实测 CT `ct-git`：`actix_web::web::scope("/service/ct-git").configure(handlers::register)`）。
export function collectServiceMounts(
  root: string,
  ns: string,
  serviceId: string,
  entries: RouteEntry[],
): string[] {
  const set = new Set<string>(routeMountHeads(entries));
  for (const text of collectServiceRouteSources(root, ns, serviceId)) {
    for (const mount of extractRouteMounts(text)) set.add(mount);
  }
  return [...set].sort();
}

/**
 * 挂载前缀**字面量**形（`/service/{x}`）：仅字母数字起头的字面段——
 * 模板/格式串（`format!("/service/{}")`）不算挂载。
 */
const MOUNT_LITERAL_RE = /^\/service\/[a-z0-9][a-z0-9_.-]*/;

/**
 * 从源码文本提取挂载前缀字面量：**任意调用的字符串实参**（前一 token = `(` 或 `,`）
 * 命中原样 `/service/{x}` 段即是——覆盖三形态：
 *   `web::scope("/service/x")`、crud 工厂 `crud_routes::<…>("/service/x")`、
 *   以及把挂载段当函数实参传入的组合形 `register_service_routes_with_guard(cfg, "/service/x")`
 *   （实测 CT `authority`）。
 */
export function extractRouteMounts(src: string): string[] {
  const out: string[] = [];
  const toks = tokenizeRust(src);
  for (let i = 0; i < toks.length; i += 1) {
    const t = toks[i] as RtTok;
    if (t.kind !== "str") continue;
    const before = toks[i - 1];
    const isArg =
      before?.kind === "punct" &&
      (before.value === "(" || before.value === ",");
    if (!isArg) continue;
    const head = MOUNT_LITERAL_RE.exec(normalizeRoutePath(t.value));
    if (head !== null) out.push(head[0]);
  }
  return out;
}

/// 从给定源码文本提取路由注册参数（**字面量集合**；动作清单交叉校验与覆盖门禁消费）。
/// 与结构化抽取同一 tokenizer ⇒ raw 字符串（`r"/{id:\d+}"`）同样可见（旧实现的
/// `"([^"]*)"` 正则对 raw 形整体失明，属生成器/门禁同盲面）。
function extractRoutes(src: string): Set<string> {
  const routes = new Set<string>();
  const toks = tokenizeRust(src);
  for (let i = 0; i < toks.length; i += 1) {
    const t = toks[i] as RtTok;
    if (t.kind !== "punct" || t.value !== "(") continue;
    const arg = toks[i + 1];
    if (arg?.kind !== "str") continue;
    const prev = toks[i - 1];
    const p2 = toks[i - 2];
    const p3 = toks[i - 3];
    const p4 = toks[i - 4];
    // 形态：`web::resource|route|scope("…")`（含 `actix_web::web::…`）与接收者链
    // `.route("…")` / `cfg.route("…")`（`Scope::route` / `ServiceConfig::route`）。
    const isRouteCallee =
      prev?.kind === "ident" &&
      (prev.value === "resource" ||
        prev.value === "route" ||
        prev.value === "scope") &&
      ((p2?.value === ":" && p3?.value === ":" && p4?.value === "web") ||
        p2?.value === ".");
    if (isRouteCallee || crudCalleeKind(toks, i) !== null)
      routes.add(arg.value);
  }
  return routes;
}

// ═══════════════════════════════════════════════════════════════════════════
// 结构化路由抽取（change `fix-openapi-doc-coverage`）
//
// 规约：`openspec/specs/openapi-external-access :: oas3-doc-live-route-coverage`。
//
// 旧实现（上面的 `extractRoutes`）是**纯字面量枚举** ⇒ 丢失 `web::scope("S")` 前缀语义：
//   web::scope("/customers").route("", web::get()…) / .route("/{id}", web::put()…)
// 的实有 CRUD 在文档中**零路径**（实测 Alioth `customer` 与 118 条 skip 警告）。
//
// 本抽取器 = 受限词法扫描 + 显式链/作用域栈（Rust 无内嵌解析器可用）：
//   · 作用域 `web::scope("S")` → 前缀入栈（`/service/{id}` 挂载前缀**剥离**）；
//   · 条目 `web::resource("R")` / `.route("P", …)` / `.route(handler)` → 路径 + 绑定方法；
//   · `crud_routes::<…>("S")` → 按 crud crate 展开（`/S` get+post、`/S/{id}` get/put/delete、
//     `/S/batch` delete；见 `Framework/backend/crud/src/handler.rs:1097`）；
//   · **无法判定的形态不产出条目**（宁缺勿滥：漏报由 `check-openapi-doc-coverage` 点名，
//     MUST NOT 发明幽灵路径污染对外合同）。
// ═══════════════════════════════════════════════════════════════════════════

/** 实有路由条目：`path` 相对 `/api/service/{service}`（`""` = 服务根），`methods` 为小写动词。 */
export interface RouteEntry {
  path: string;
  methods: string[];
}

/** HTTP 方法名 → 是否为 `web::<method>()` 形态。 */
const ROUTE_METHOD_NAMES = new Set([
  "get",
  "post",
  "put",
  "patch",
  "delete",
  "head",
  "options",
  "trace",
  "connect",
]);

/**
 * 挂载前缀形（`/service/{id}`）：**保留在条目路径中**——文档路径 = `/api` + 注册路径，
 * 与运行时一致（服务自带挂载：`lib.rs` 的 `web::scope("/service/{id}")`，或 handler 内
 * 直接写全路径，如 `crud_routes::<…>("/service/bin-locations")`；实测 CT 服务的挂载段
 * 与 service.json id 不同名 ⇒ 不得用 serviceId 合成）。
 */
const MOUNT_HEAD_RE = /^\/service\/[^/]+/;

/**
 * 服务挂载前缀集合（**来自注册字面量自身**，非 serviceId）：
 * 条目路径已含作用域前缀 ⇒ 凡以 `/service/…` 起头的条目即携带其挂载段。
 */
export function routeMountHeads(routes: RouteEntry[]): string[] {
  const set = new Set<string>();
  for (const r of routes) {
    const head = MOUNT_HEAD_RE.exec(normalizeRoutePath(r.path));
    if (head !== null) set.add(head[0]);
  }
  return [...set].sort();
}

/**
 * 条目路径 → 文档路径（`/service/…` 头保留；相对路径按**注册字面量的挂载前缀**补 `/api`）。
 *
 * 相对路径（未带挂载段的条目，典型形态 = 跨文件 `configure_routes` 注册的 handler 片段）
 * 只在挂载前缀**唯一**时合成；0 个或多个挂载 ⇒ `undefined`（不可判定 ⇒ 不落文档：
 * MUST NOT 用 serviceId 合成幽灵根路径，也 MUST NOT 任选一个挂载）。
 */
export function docPathFor(
  entryPath: string,
  mounts: string[],
): string | undefined {
  const p = normalizeRoutePath(entryPath);
  if (p.startsWith("/service/")) return `/api${p}`;
  if (mounts.length !== 1) return undefined;
  return normalizeRoutePath(`/api${mounts[0] as string}${p}`);
}

/** 条目路径的**挂载相对**形（实体段判定用；无挂载头 ⇒ 原样）。 */
function mountRelative(entryPath: string): string {
  return normalizeRoutePath(
    normalizeRoutePath(entryPath).replace(MOUNT_HEAD_RE, ""),
  );
}

/**
 * PEP 同规则 scope 实体名（`common::openapi_scope::service_entity_from_path` 镜像）：
 * `/api/service/{svc}/{entity}[/…]` ⇒ `{entity}`（`-` → `_`）；
 * `/api/service/{svc}`（服务根）⇒ `service_{svc}`。生成侧与 PEP 唯此一处派生。
 */
function scopeEntityFromDocPath(docPath: string): string {
  const segs = docPath
    .replace(/^\/api\/service\/?/, "")
    .split("/")
    .filter((s) => s !== "");
  const rt =
    segs.length >= 2 ? (segs[1] as string) : `service_${segs[0] ?? ""}`;
  return rt.replace(/-/g, "_");
}

type RtTok = { kind: "ident" | "str" | "punct"; value: string; depth: number };

/**
 * 受限词法扫描：跳过注释（含嵌套块注释）与字符串正文（raw/byte 字符串整体跳过），
 * 保留标识符、字符串值与标点；`depth` = 该 token **之前**的定界符深度。
 */
function tokenizeRust(src: string): RtTok[] {
  const toks: RtTok[] = [];
  let depth = 0;
  let i = 0;
  const isIdentStart = (c: string): boolean => /[A-Za-z_]/.test(c);
  const isIdentPart = (c: string): boolean => /[A-Za-z0-9_]/.test(c);
  while (i < src.length) {
    const c = src[i] as string;
    const c2 = src[i + 1];
    if (c === "/" && c2 === "/") {
      const nl = src.indexOf("\n", i);
      if (nl < 0) break;
      i = nl + 1;
      continue;
    }
    if (c === "/" && c2 === "*") {
      let lvl = 1;
      i += 2;
      while (i < src.length && lvl > 0) {
        if (src[i] === "/" && src[i + 1] === "*") {
          lvl += 1;
          i += 2;
        } else if (src[i] === "*" && src[i + 1] === "/") {
          lvl -= 1;
          i += 2;
        } else {
          i += 1;
        }
      }
      continue;
    }
    // 字符串字面量族：
    //   · raw 字符串 `r"…"` / `r#"…"#` / `r##"…"##` → **str token**（raw 无转义，正文原样；
    //     路由注册实测形态 `web::resource(r"/{id:\d+}")`，旧实现整体跳 ⇒ 端点消失）；
    //   · byte / byte-raw（`b"…"` / `br"…"` / `rb"…"`）→ 非 `&str`，永不作路由参数，跳过。
    if (c === "r" || c === "b") {
      const m = /^(?:br|rb|b|r)(#*)"/.exec(src.slice(i, i + 12));
      if (m !== null) {
        const hashes = m[1] as string;
        const close = `"${hashes}`;
        const start = i + m[0].length;
        const end = src.indexOf(close, start);
        if (m[0] === `r${hashes}"`) {
          toks.push({
            kind: "str",
            value: src.slice(start, end < 0 ? src.length : end),
            depth,
          });
        }
        i = end < 0 ? src.length : end + close.length;
        continue;
      }
    }
    if (c === '"') {
      let j = i + 1;
      let val = "";
      while (j < src.length) {
        if (src[j] === "\\") {
          val += src[j + 1] ?? "";
          j += 2;
          continue;
        }
        if (src[j] === '"') break;
        val += src[j];
        j += 1;
      }
      toks.push({ kind: "str", value: val, depth });
      i = j + 1;
      continue;
    }
    if (c === "'") {
      // 字符字面量（'\n' / '\u{…}'）vs 生命周期（'a）——两者都不是判定面
      if (src[i + 1] === "\\") {
        const endq = src.indexOf("'", i + 2);
        i = endq < 0 ? i + 2 : endq + 1;
        continue;
      }
      if (src[i + 2] === "'") {
        i += 3;
        continue;
      }
      i += 1;
      while (i < src.length && isIdentPart(src[i] as string)) i += 1;
      continue;
    }
    if (/[0-9]/.test(c)) {
      while (i < src.length && /[0-9a-zA-Z_.]/.test(src[i] as string)) i += 1;
      continue;
    }
    if (isIdentStart(c)) {
      let j = i;
      while (j < src.length && isIdentPart(src[j] as string)) j += 1;
      toks.push({ kind: "ident", value: src.slice(i, j), depth });
      i = j;
      continue;
    }
    if (c === "(" || c === "[" || c === "{") {
      toks.push({ kind: "punct", value: c, depth });
      depth += 1;
      i += 1;
      continue;
    }
    if (c === ")" || c === "]" || c === "}") {
      toks.push({ kind: "punct", value: c, depth });
      depth = Math.max(0, depth - 1);
      i += 1;
      continue;
    }
    if (/\s/.test(c)) {
      i += 1;
      continue;
    }
    toks.push({ kind: "punct", value: c, depth });
    i += 1;
  }
  return toks;
}

/**
 * 路径规范化：折叠重复斜杠、去尾斜杠、`{name:regex}` → `{name}`（OAS 模板合法形）。
 *
 * 正则约束可含花括号（`{id:\d{1,3}}`）⇒ 按**配平括号**取参数段：`[^}]*` 会在内层
 * `}` 处截断并留下游离 `}`（非法模板）。
 */
export function normalizeRoutePath(p: string): string {
  let out = "";
  for (let i = 0; i < p.length; i += 1) {
    if (p[i] !== "{") {
      out += p[i];
      continue;
    }
    let depth = 0;
    let close = -1;
    for (let j = i; j < p.length; j += 1) {
      if (p[j] === "{") depth += 1;
      else if (p[j] === "}") {
        depth -= 1;
        if (depth === 0) {
          close = j;
          break;
        }
      }
    }
    if (close < 0) {
      out += p.slice(i);
      break;
    }
    const inner = p.slice(i + 1, close);
    const colon = inner.indexOf(":");
    out += colon >= 0 ? `{${inner.slice(0, colon)}}` : `{${inner}}`;
    i = close;
  }
  out = out.replace(/\/{2,}/g, "/");
  if (out.length > 1 && out.endsWith("/")) out = out.slice(0, -1);
  return out === "/" ? "" : out;
}

/** 作用域前缀 + 字面量拼接（前缀 `''` = 服务根）。 */
function joinRoutePath(prefix: string, lit: string): string {
  if (lit === "") return normalizeRoutePath(prefix);
  if (lit.startsWith("/")) return normalizeRoutePath(`${prefix}${lit}`);
  return normalizeRoutePath(prefix === "" ? `/${lit}` : `${prefix}/${lit}`);
}

/** 判定 `(` 之前的 callee：`crud`（`crud_routes*`）/ `refs`（`crud_ref_routes`）/ null（泛型已跳过）。 */
function crudCalleeKind(
  toks: RtTok[],
  parenIndex: number,
): "crud" | "refs" | null {
  let genericDepth = 0;
  for (let k = parenIndex - 1; k >= 0 && parenIndex - k <= 80; k -= 1) {
    const t = toks[k] as RtTok;
    if (t.kind === "punct") {
      if (t.value === ">") genericDepth += 1;
      else if (t.value === "<") genericDepth -= 1;
      else if (t.value === ")" || t.value === "]" || t.value === "}")
        return null;
      else if (t.value === ";" || t.value === "=") return null;
      continue;
    }
    if (t.kind === "ident" && genericDepth === 0) {
      if (t.value === "crud_routes" || t.value === "crud_routes_with_refs")
        return "crud";
      if (t.value === "crud_ref_routes") return "refs";
    }
  }
  return null;
}

/**
 * 取调用实参中**第二个**字符串字面量（逗号分隔、同一层级）；缺失/非字面量 ⇒ `undefined`。
 * 用于框架路由工厂 `(cfg, "<base>", …)` 的基址抽取。
 */
function secondStringArg(
  toks: RtTok[],
  parenIndex: number,
): string | undefined {
  const openDepth = toks[parenIndex]?.depth ?? 0;
  let commas = 0;
  for (let j = parenIndex + 1; j < toks.length; j += 1) {
    const tk = toks[j] as RtTok;
    if (tk.depth <= openDepth) return undefined; // 调用已闭合
    if (tk.depth !== openDepth + 1) continue;
    if (tk.kind === "punct" && tk.value === ",") {
      commas += 1;
      continue;
    }
    if (tk.kind === "str" && commas >= 1) return tk.value;
  }
  return undefined;
}

/**
 * `.route(…)` 调用链的接收者判别（作用域根 route 判定）：从 `.route` 的 `(` 起，
 * 沿 `recv.route(…)` 链回溯到链根，判别 `web::scope` / `web::resource`；
 * 未知接收者 ⇒ `null`（不可判定，MUST NOT 回落当前前缀——否则生出幽灵根路径）。
 */
function chainReceiverKind(
  toks: RtTok[],
  parenIndex: number,
): "scope" | "resource" | null {
  const ident = (t: RtTok | undefined, v: string): boolean =>
    t?.kind === "ident" && t.value === v;
  const colon = (t: RtTok | undefined): boolean =>
    t?.kind === "punct" && t.value === ":";
  let idx = parenIndex;
  for (let guard = 0; guard < 64; guard += 1) {
    if (!ident(toks[idx - 1], "route")) return null;
    const dot = toks[idx - 2];
    if (!(dot?.kind === "punct" && dot.value === ".")) return null;
    const prevClose = toks[idx - 3];
    if (!(prevClose?.kind === "punct" && prevClose.value === ")")) return null;
    let depth = 0;
    let open = -1;
    for (let k = idx - 3; k >= 0; k -= 1) {
      const tk = toks[k] as RtTok;
      if (tk.kind !== "punct") continue;
      if (tk.value === ")") depth += 1;
      else if (tk.value === "(") {
        depth -= 1;
        if (depth === 0) {
          open = k;
          break;
        }
      }
    }
    if (open < 0 || open < 4) return null;
    const webCall = colon(toks[open - 2]) && colon(toks[open - 3]);
    if (webCall && ident(toks[open - 4], "web")) {
      if (ident(toks[open - 1], "scope")) return "scope";
      if (ident(toks[open - 1], "resource")) return "resource";
    }
    if (!ident(toks[open - 1], "route")) return null;
    idx = open;
  }
  return null;
}

/**
 * actix **属性宏**路由（`#[get("/x")]` / `#[post]` / …）→ handler 函数名映射。
 *
 * 实测形态（SE `budget-core`）：`#[get("/budgets")] pub async fn list_budgets(…)` +
 * `cfg.service(list_budgets).service(create_budget)…` —— 路由**不在**任何 `web::resource`
 * / `.route("…")` 字面量里，纯字面量抽取会整服务丢（旧实现靠 service.json 实体合成出
 * `/budget-core/*` 幽灵路径）。属性宏与 `fn` 可跨文件（service 源集按整树拼接），故按
 * **函数名**归并；同名函数取并集（宁多勿丢，重复路径由 record 合并）。
 *
 * 记录 `path`（缺省 `""` = 挂载根），方法绑定由 `.service(<fn>)` 处完成。
 */
function collectAttrRoutes(
  toks: RtTok[],
): Map<string, Array<{ method: string; path: string }>> {
  const out = new Map<string, Array<{ method: string; path: string }>>();
  for (let i = 0; i < toks.length; i += 1) {
    const t = toks[i] as RtTok;
    if (t.kind !== "punct" || t.value !== "#") continue;
    let j = i + 1;
    if (!(toks[j]?.kind === "punct" && toks[j]?.value === "[")) continue;
    j += 1;
    // 可选限定前缀（`actix_web::get`）
    if (
      toks[j]?.kind === "ident" &&
      toks[j + 1]?.value === ":" &&
      toks[j + 2]?.value === ":"
    ) {
      j += 3;
    }
    const nameTok = toks[j];
    if (nameTok?.kind !== "ident" || !ROUTE_METHOD_NAMES.has(nameTok.value))
      continue;
    const method = nameTok.value;
    let path = "";
    j += 1;
    if (toks[j]?.kind === "punct" && toks[j].value === "(") {
      const arg = toks[j + 1];
      if (arg?.kind === "str") path = arg.value;
    }
    // 属性与 `fn` 之间只允许其它属性/可见性修饰；遇 `;` `{` `}` 视为不修饰函数
    let k = j;
    while (k < toks.length) {
      const tk = toks[k] as RtTok;
      if (
        tk.kind === "punct" &&
        (tk.value === ";" || tk.value === "{" || tk.value === "}")
      )
        break;
      if (tk.kind === "ident" && tk.value === "fn") break;
      k += 1;
    }
    if (!(toks[k]?.kind === "ident" && toks[k]?.value === "fn")) continue;
    const fnName = toks[k + 1];
    if (fnName?.kind !== "ident") continue;
    const list = out.get(fnName.value) ?? [];
    list.push({ method, path });
    out.set(fnName.value, list);
  }
  return out;
}

/**
 * 结构化路由抽取（见本节头注）：产出**相对 service 根**的实有路径 + 绑定方法。
 * 同一路径多次注册 ⇒ 方法合并。
 */
export function extractRouteEntries(src: string): RouteEntry[] {
  const toks = tokenizeRust(src);
  const attrRoutes = collectAttrRoutes(toks);
  const acc = new Map<string, Set<string>>();
  const scopes: { prefix: string; base: number }[] = [];
  const entries: { path: string; methods: Set<string>; base: number }[] = [];
  const curPrefix = (): string =>
    scopes.length > 0 ? scopes[scopes.length - 1]!.prefix : "";
  const record = (path: string, methods: Iterable<string>): void => {
    const key = normalizeRoutePath(path);
    const set = acc.get(key) ?? new Set<string>();
    for (const m of methods) set.add(m);
    if (set.size > 0) acc.set(key, set);
  };
  const openEntry = (path: string, base: number): void => {
    entries.push({ path, methods: new Set<string>(), base });
  };
  const bindMethod = (name: string, depth: number): void => {
    for (let k = entries.length - 1; k >= 0; k -= 1) {
      const e = entries[k] as { base: number; methods: Set<string> };
      if (e.base <= depth) {
        e.methods.add(name);
        return;
      }
    }
  };
  const closeTo = (after: number, statementEnd: boolean): void => {
    while (entries.length > 0) {
      const top = entries[entries.length - 1]!;
      if (statementEnd ? top.base >= after : top.base > after) {
        const done = entries.pop()!;
        record(done.path, done.methods);
      } else break;
    }
    while (scopes.length > 0) {
      const top = scopes[scopes.length - 1]!;
      if (statementEnd ? top.base >= after : top.base > after) scopes.pop();
      else break;
    }
  };
  const ident = (t: RtTok | undefined, v: string): boolean =>
    t?.kind === "ident" && t.value === v;
  const colon = (t: RtTok | undefined): boolean =>
    t?.kind === "punct" && t.value === ":";

  for (let i = 0; i < toks.length; i += 1) {
    const t = toks[i]!;
    if (t.kind === "punct") {
      if (t.value === ";") {
        closeTo(t.depth, true);
        continue;
      }
      if (t.value === ")" || t.value === "]" || t.value === "}") {
        closeTo(t.depth - 1, false);
        continue;
      }
      if (t.value !== "(") continue;
    } else continue;

    const prev = toks[i - 1];
    const p2 = toks[i - 2];
    const p3 = toks[i - 3];
    const p4 = toks[i - 4];
    const arg = toks[i + 1];

    // web::scope("S")：前缀入栈（含 `/service/{id}` 挂载段——文档路径 = /api + 注册路径全形）
    if (ident(prev, "scope") && colon(p2) && colon(p3) && ident(p4, "web")) {
      if (arg?.kind === "str") {
        scopes.push({
          prefix: joinRoutePath(curPrefix(), arg.value),
          base: t.depth,
        });
      }
      continue;
    }
    // web::resource("R")：条目开启（其后 `.route(handler)` 绑方法）
    if (ident(prev, "resource") && colon(p2) && colon(p3) && ident(p4, "web")) {
      if (arg?.kind === "str")
        openEntry(joinRoutePath(curPrefix(), arg.value), t.depth);
      continue;
    }
    // web::<method>()：绑定到最内层仍开放的条目
    if (
      prev?.kind === "ident" &&
      ROUTE_METHOD_NAMES.has(prev.value) &&
      colon(p2) &&
      colon(p3) &&
      ident(p4, "web")
    ) {
      bindMethod(prev.value, t.depth);
      continue;
    }
    // `.route(…)` / `cfg.route(…)`：字符串形 = 路径条目；handler 形 = 接收者方法绑定
    if (ident(prev, "route") && p2?.kind === "punct" && p2.value === ".") {
      if (arg?.kind === "str")
        openEntry(joinRoutePath(curPrefix(), arg.value), t.depth);
      else if (chainReceiverKind(toks, i) === "scope")
        // `web::scope("S").route(handler)`：作用域根本身即资源（actix `Scope::route`）
        openEntry(curPrefix(), t.depth);
      // 其余（resource 非字面量路径 / 未知接收者）⇒ 不产出条目（MUST NOT 回落当前前缀）
      continue;
    }
    // `.service(<fn>)` / `cfg.service(<fn>)`：属性宏路由挂到当前作用域
    // （`#[get("/x")] fn h` + `.service(h)`；无本文件作用域栈时 → 服务级挂载前缀解析）
    if (
      ident(prev, "service") &&
      ((p2?.kind === "punct" && p2.value === ".") || (colon(p2) && colon(p3)))
    ) {
      if (arg?.kind === "ident") {
        for (const r of attrRoutes.get(arg.value) ?? []) {
          openEntry(joinRoutePath(curPrefix(), r.path), t.depth);
          bindMethod(r.method, t.depth);
        }
      }
      continue;
    }
    // crud 路由工厂：语法糖展开（同 crud crate handler.rs 实现）
    const crudKind = crudCalleeKind(toks, i);
    if (crudKind !== null && arg?.kind === "str") {
      const base = joinRoutePath(curPrefix(), arg.value);
      if (crudKind === "refs") {
        record(`${base}/refs`, ["get"]);
        record(`${base}/refs/{id}`, ["get"]);
      } else {
        record(base, ["get", "post"]);
        record(`${base}/{id}`, ["get", "put", "delete"]);
        record(`${base}/batch`, ["delete"]);
      }
      continue;
    }
    // 框架 ontology 路由工厂：`crud::ontology_handler::{ontology_routes,
    // ontology_routes_with_reference}(cfg, "<base>", …)` —— 注册形单源 =
    // `Framework/backend/crud/src/ontology_handler.rs`。基址取**第二个实参的字面量**；
    // 非字面量（变量/`format!`）⇒ 不产出（宁缺勿滥）。
    if (
      (ident(prev, "ontology_routes") ||
        ident(prev, "ontology_routes_with_reference")) &&
      t.kind === "punct" &&
      t.value === "("
    ) {
      const baseLit = secondStringArg(toks, i);
      if (baseLit !== undefined) {
        const base = joinRoutePath(curPrefix(), baseLit);
        record(`${base}/leaf/{table}`, ["get", "post"]);
        record(`${base}/leaf/{table}/{id}`, ["get", "delete"]);
        if (prev.value === "ontology_routes_with_reference") {
          record(`${base}/reference/{table}`, ["get"]);
          record(`${base}/reference/{table}/{id}`, ["get"]);
        }
      }
      continue;
    }
  }
  // 语句未以 `;` 收尾的尾部条目（如文件末尾）
  closeTo(-1, false);
  return [...acc.entries()].map(([path, methods]) => ({
    path,
    methods: [...methods],
  }));
}

/// 递归收集目录下全部 .rs 源码（字符串拼接）。
/// 函数级可达性源码收集：只取壳显式 `.configure(crate::mod::fn)` 的**函数体**，
/// 并沿同 crate 内的被调函数（BFS）展开；未挂载的同模块其它函数（如
/// `identity-org::handlers::crud::register_business_domain` 的业务 CRUD）不进入文档。
/// 目的：文档路径 = 运行时实际挂载面（2026-11-03 实测 isahl-db 文档多出 bill-checks 6 条）。
export function collectSourceTreeForFns(
  root: string,
  refs: { mod: string[]; fn: string }[],
): string {
  if (!existsSync(root)) return "";
  type FileRec = { rel: string[]; text: string };
  const files: FileRec[] = [];
  const walk = (dir: string, rel: string[]): void => {
    for (const name of readdirSync(dir, { withFileTypes: true })) {
      const p = join(dir, name.name);
      if (name.isDirectory()) {
        walk(p, [...rel, name.name]);
        continue;
      }
      if (!name.name.endsWith(".rs")) continue;
      const stem = name.name.slice(0, -3);
      const modPath =
        stem === "lib" || stem === "main"
          ? rel
          : stem === "mod"
            ? rel
            : [...rel, stem];
      files.push({ rel: modPath, text: readFileSync(p, "utf-8") });
    }
  };
  walk(root, []);

  // 定义索引：`mod::fn` 精确键（同名 fn 跨模块合法——register 在 identity/contacts/org_tree/subjects 各有一份），
  // 以及裸 fn 名 → 全部定义（被调函数解析用；同名多份一并纳入，宁多不漏）。
  type Hit = { file: FileRec; start: number; end: number; name: string };
  const exact = new Map<string, Hit>();
  const byName = new Map<string, Hit[]>();
  for (const f of files) {
    for (const m of f.text.matchAll(/\bfn\s+([a-z_][A-Za-z0-9_]*)\s*\(/g)) {
      const name = m[1];
      const start = m.index ?? 0;
      const end = braceBlockEnd(f.text, start);
      if (end <= start) continue;
      exact.set(`${f.rel.join("::")}::${name}`, { file: f, start, end, name });
      const list = byName.get(name) ?? [];
      list.push({ file: f, start, end, name });
      byName.set(name, list);
    }
  }

  const out: string[] = [];
  const seen = new Set<string>();
  const queue: Hit[] = [];
  for (const r of refs) {
    const key = `${[...r.mod, r.fn].join("::")}`;
    const hit = exact.get(key);
    if (hit === undefined) {
      // 定位不到（宏生成/条件编译）⇒ 回退整 crate（漏报不可接受，误报由覆盖门禁点名）
      return collectSourceTree(root);
    }
    const id = `${hit.file.rel.join("::")}:${hit.start}`;
    if (!seen.has(id)) {
      seen.add(id);
      queue.push(hit);
    }
  }
  while (queue.length > 0) {
    const hit = queue.shift() as Hit;
    out.push(hit.file.text.slice(hit.start, hit.end));
    // 同 crate 的其它 fn 调用（含 `crate::…::fn(` 与裸 `fn(`）
    for (const c of hit.file.text
      .slice(hit.start, hit.end)
      .matchAll(/\b([a-z_][A-Za-z0-9_]*)\s*\(/g)) {
      // 自引用：切片以 `fn name(` 开头，会被扫到 name( ⇒ 跳过同名定义，否则同名跨模块串味
      if (c[1] === hit.name) continue;
      for (const callee of byName.get(c[1]) ?? []) {
        const id = `${callee.file.rel.join("::")}:${callee.start}`;
        if (seen.has(id)) continue;
        seen.add(id);
        queue.push(callee);
      }
    }
  }
  return out.join("\n");
}

/// 从 `fn` 起点的 `{` 开始做花括号配对，返回闭合 `}` 之后索引（失败 = -1）
function braceBlockEnd(text: string, from: number): number {
  const open = text.indexOf("{", from);
  if (open < 0) return -1;
  let depth = 0;
  for (let i = open; i < text.length; i += 1) {
    const ch = text[i];
    if (ch === "{") depth += 1;
    else if (ch === "}") {
      depth -= 1;
      if (depth === 0) return i + 1;
    }
  }
  return -1;
}

function collectSourceTree(root: string): string {
  if (!existsSync(root)) return "";
  let text = "";
  const walk = (dir: string): void => {
    for (const name of readdirSync(dir, { withFileTypes: true })) {
      const p = join(dir, name.name);
      if (name.isDirectory()) walk(p);
      else if (name.name.endsWith(".rs")) text += readFileSync(p, "utf-8");
    }
  };
  walk(root);
  return text;
}

/// 路由模板归一：`{...}` 参数段 → `{}`（比对用）。参数**命名**差异（`{id}` vs `{waybill_id}`）
/// 不是路由漂移（同一 actix 路由）；真漂移 = 段数或字面段不一致。
function normalizeRouteTemplate(route: string): string {
  return route.replace(/\{[^}]*\}/g, "{}");
}

function crossCheckActionPaths(
  root: string,
  ns: string,
  serviceId: string,
  items: ActionItem[],
): string[] {
  const routes = collectHandlerRoutes(root, ns, serviceId);
  if (routes.size === 0) return []; // 无 handler 源码（如纯契约 service）→ 跳过
  const normalizedRoutes = new Set([...routes].map(normalizeRouteTemplate));
  const mismatches: string[] = [];
  for (const a of items) {
    if (a.direction === "outbound") continue;
    const rel: string = a.path || "";
    if (rel === "") {
      // 服务根动作：handler 注册 route("") / resource("")
      if (!routes.has("")) mismatches.push(`(root) route("") 缺失`);
      continue;
    }
    if (!normalizedRoutes.has(normalizeRouteTemplate(rel)))
      mismatches.push(rel);
  }
  return mismatches;
}

function pascalToKebab(s: string): string {
  // ContractMatter → contract-matter
  return s
    .replace(/([a-z0-9])([A-Z])/g, "$1-$2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1-$2")
    .replace(/_/g, "-")
    .toLowerCase();
}

/// 动作 scope 动词（对齐 `pep/middleware.rs::method_to_action` 委托的
/// `ngac_contract::action_for_method`：GET=read / POST=create / PUT|PATCH=update /
/// DELETE=delete）。未知动词 MUST NOT 缺省——PEP 对未知动词要求不可授予的
/// `access:{rt}`，文档若缺省 `create` 即与执行分歧（review M70 r1 P3）⇒ fail-closed。
const SCOPE_VERB_BY_METHOD: Record<string, string> = {
  get: "read",
  post: "create",
  put: "update",
  patch: "update",
  delete: "delete",
};

/// PEP 映射面动词（单一来源 = 上表键集）：其余动词（head/options/trace/connect）
/// 不生成文档契约——PEP 对其要求不可授予的 `access:{rt}`。
const PEP_METHOD_VERBS = new Set(Object.keys(SCOPE_VERB_BY_METHOD));

/// 端点所需 scope（PEP 同规则推导，2026-10-07 口径修正）：`{verb}:{实体}`，实体由
/// **最终文档路径**派生（`scopeEntityFromDocPath`，与
/// `common::openapi_scope::service_entity_from_path` 同形；如 `/quality/evaluations` → `quality`，
/// 服务根 ⇒ `service_{svc}`）——CRUD / 动作 / 兜底端点共用同一推导（禁第二份）。
/// 未知动词 fail-closed（PEP 对未知动词要求不可授予的 `access:{rt}`）。
export function scopeForDocPath(docPath: string, method: string): string {
  const verb = SCOPE_VERB_BY_METHOD[method];
  if (!verb) {
    throw new OpenapiDocError(
      `动词不在 PEP 映射面（get/post/put/patch/delete）: ${method}` +
        `（PEP 对未知动词要求 access:${scopeEntityFromDocPath(docPath)}，不可经签发面授予——拒绝生成文档）`,
    );
  }
  return `${verb}:${scopeEntityFromDocPath(docPath)}`;
}

/// provider 派发键形状（`[a-z0-9-]+`）——与 `outbound_admin.rs::is_slug`、适配器目录代号、
/// `instantiate-ns-host` 生成的 feature 名同形：形状漂移即跨面失配，故在生成期 fail-closed。
/// 规约：`openspec/specs/openapi-external-access :: oas3-outbound-contract-provider-binding`。
const PROVIDER_SLUG_RE = /^[a-z0-9-]+$/;

// ═══════════════════════════════════════════════════════════════════════════
// 流程操作契约（change `add-framework-operation-contracts` 任务 1.2）
//
// 声明面 = `service.json#services[]` 中带 `operationId` 的条目：只持端点、契约引用
// （`inputContractRef` / `outputContractRef`）与组合根执行体键（`handler`），
// **MUST NOT** 内联字段数组/formSchema（手工字段副本 = 第二真源）。
//
// 契约面 = alioth-gen `operation_contract_scan` 从 Service 后端 Rust DTO 生成的
// `backend/generated/frontend/operations/contracts.json`（`meta_model::OperationSpec` 形态）。
// 字段真源 = Rust DTO；本生成器只**读取**该产物，MUST NOT 在 TS 侧复制字段定义。
//
// 四轴对账（任一不符 fail-closed，杜绝幽灵契约静默入文档）：
//   ① 声明 ↔ 生成契约 id 1:1（缺契约 / 孤儿契约）；
//   ② 契约 endpoint/handler/service 与声明逐字一致（生成物陈旧即红）；
//   ③ 声明端点 MUST 有 handler 路由实现（结构化路由抽取，挂载前缀可唯一归因）；
//   ④ 操作 MUST 声明 handler 与 outputContractRef（无输出契约不得冒充流程输出能力）。
// ═══════════════════════════════════════════════════════════════════════════

/** `service.json#services[]` 操作声明条目（原始 JSON 形态；字段只在消费处校验）。 */
export type OperationDeclaration = Record<string, unknown>;

/** 生成契约条目的字段（`meta_model::FieldSpec` 的 serde 子集）。 */
export interface OperationContractField {
  name?: { raw?: string; camel?: string; snake?: string };
  field_type?: unknown;
  description?: string | null;
  nullable?: boolean;
}

/** 生成契约条目（`meta_model::OperationSpec` 的 serde 形态）。 */
export interface OperationContractEntry {
  name?: { raw?: string; snake?: string; camel?: string; pascal?: string; kebab?: string };
  description?: string | null;
  inputs?: OperationContractField[];
  outputs?: OperationContractField[];
  service?: string | null;
  endpoint?: string | null;
  handler?: string | null;
  confirmation?: string | null;
  [key: string]: unknown;
}

/** 契约产物路径（与 alioth-gen `write_service_contracts` 同址，单一真源）。 */
export function operationContractsPath(
  root: string,
  namespace: string,
  serviceId: string,
): string {
  return join(
    gatewaySourcesKindDir(root, namespace, "Services"),
    serviceId,
    "backend",
    "generated",
    "frontend",
    "operations",
    "contracts.json",
  );
}

/** 内联 schema 键：出现即「手工字段副本」——必须由生成契约供给。 */
const INLINE_SCHEMA_KEYS = ["fields", "formSchema", "inputSchema", "outputSchema"] as const;

/** 声明面过滤：只保留带非空 `operationId` 的条目。 */
export function declaredOperations(
  services: unknown,
): OperationDeclaration[] {
  if (!Array.isArray(services)) return [];
  return services.filter(
    (entry): entry is OperationDeclaration =>
      !!entry &&
      typeof entry === "object" &&
      typeof (entry as OperationDeclaration).operationId === "string" &&
      ((entry as OperationDeclaration).operationId as string).trim() !== "",
  );
}

/** 读取 Service 的生成契约产物（声明面存在而产物缺失 = 契约链断裂 ⇒ fail-closed）。 */
export function readOperationContracts(
  root: string,
  namespace: string,
  serviceId: string,
): OperationContractEntry[] {
  const file = operationContractsPath(root, namespace, serviceId);
  let text: string;
  try {
    text = readFileSync(file, "utf-8");
  } catch (e) {
    if ((e as NodeJS.ErrnoException).code === "ENOENT") {
      throw new OpenapiDocError(
        `[openapi] ${serviceId} 声明了流程操作但缺少生成契约产物: ${file}` +
          `（重生成：cargo run -p alioth-gen --bin operation-contracts -- <service-dir>）`,
      );
    }
    throw e;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch (e) {
    throw new OpenapiDocError(
      `[openapi] ${serviceId} 生成契约 JSON 解析失败: ${file}: ${e instanceof Error ? e.message : String(e)}`,
    );
  }
  if (!Array.isArray(parsed)) {
    throw new OpenapiDocError(
      `[openapi] ${serviceId} 生成契约 MUST 为 OperationSpec 数组: ${file}`,
    );
  }
  return parsed as OperationContractEntry[];
}

/** `field_type` 的 serde 形态 → 枚举名（标量 = 字符串；Enum/Reference = 单键对象）。 */
function fieldTypeVariant(fieldType: unknown): {
  kind: string;
  value?: string;
} {
  if (typeof fieldType === "string") return { kind: fieldType };
  if (fieldType && typeof fieldType === "object") {
    const [kind, value] = Object.entries(
      fieldType as Record<string, unknown>,
    )[0] ?? ["Json", undefined];
    return { kind: kind ?? "Json", value: typeof value === "string" ? value : undefined };
  }
  return { kind: "Json" };
}

/**
 * 契约字段 → OAS3 schema。类型映射与 alioth-gen 实体 schema（`api/schemas.rs`）同形，
 * **唯一差异 = `Reference`**：引用/主键 id 在 JSON wire 上以 string 承载
 * （`ID_JSON_PRECISION` + `common::serde_zuid`）⇒ MUST NOT 生成为 integer。
 */
export function operationFieldSchema(field: OperationContractField): Record<string, unknown> {
  const { kind, value } = fieldTypeVariant(field.field_type);
  const schema: Record<string, unknown> = {};
  switch (kind) {
    case "Text":
      schema.type = "string";
      break;
    case "Integer":
      schema.type = "integer";
      schema.format = "int32";
      break;
    case "BigInt":
      schema.type = "integer";
      schema.format = "int64";
      break;
    case "Decimal":
      schema.type = "number";
      schema.format = "double";
      break;
    case "Boolean":
      schema.type = "boolean";
      break;
    case "DateTime":
      schema.type = "string";
      schema.format = "date-time";
      break;
    case "Uuid":
      schema.type = "string";
      schema.format = "uuid";
      break;
    case "Json":
      schema.type = "object";
      break;
    case "Enum":
      schema.type = "string";
      break;
    case "Reference":
      schema.type = "string";
      if (value) schema.description = `引用 id（${value}），JSON 以字符串承载`;
      break;
    default:
      schema.type = "string";
      break;
  }
  if (field.description) schema.description = field.description;
  if (field.nullable === true) schema.nullable = true;
  return schema;
}

/** 契约字段集 → OAS3 object schema（required = 非 nullable 字段）。 */
function operationObjectSchema(
  fields: readonly OperationContractField[],
): Record<string, unknown> {
  const properties: Record<string, unknown> = {};
  const required: string[] = [];
  for (const field of fields) {
    const raw = field.name?.raw ?? field.name?.camel;
    if (!raw) continue;
    properties[raw] = operationFieldSchema(field);
    if (field.nullable !== true) required.push(raw);
  }
  const schema: Record<string, unknown> = { type: "object", properties };
  if (required.length > 0) schema.required = required;
  return schema;
}

/** 文档路径内的路径参数（`{name}`）→ OAS3 path parameter（id 语义一律 string）。 */
function pathParameters(
  docPath: string,
): Array<Record<string, unknown>> {
  const seen = new Set<string>();
  const params: Array<Record<string, unknown>> = [];
  for (const m of docPath.matchAll(/\{([^}]+)\}/g)) {
    const name = m[1].trim();
    if (!name || seen.has(name)) continue;
    seen.add(name);
    params.push({
      name,
      in: "path",
      required: true,
      schema: { type: "string" },
    });
  }
  return params;
}

/** `POST /projects/{id}/transition` → `{method: "post", path: "/projects/{id}/transition"}`。 */
function parseOperationEndpoint(
  raw: string,
  serviceId: string,
  operationId: string,
): { method: string; path: string } {
  const m = /^(GET|POST|PUT|DELETE|PATCH)\s+(\S+)$/.exec(raw.trim());
  if (!m) {
    throw new OpenapiDocError(
      `[openapi] ${serviceId}/${operationId} endpoint MUST 形如 "POST /path": ${JSON.stringify(raw)}`,
    );
  }
  const path = normalizeRoutePath(m[2].startsWith("/") ? m[2] : `/${m[2]}`);
  if (path === "") {
    throw new OpenapiDocError(
      `[openapi] ${serviceId}/${operationId} endpoint 路径为空: ${JSON.stringify(raw)}`,
    );
  }
  return { method: m[1].toLowerCase(), path };
}

/** 实有路由 → `<method> <template>` 集合（模板参数名归一：id 命名差异非漂移）。 */
function implementedEndpoints(
  routes: readonly RouteEntry[],
  mounts: readonly string[],
): Set<string> {
  const implemented = new Set<string>();
  for (const route of routes) {
    const docPath = docPathFor(normalizeRoutePath(route.path), mounts as string[]);
    if (docPath === undefined) continue;
    for (const method of route.methods) {
      implemented.add(`${method} ${normalizeRouteTemplate(docPath)}`);
    }
  }
  return implemented;
}

/** `submit-order` → `SubmitOrder`（组件 schema 名用；非字母段折叠）。 */
function pascalCase(raw: string): string {
  return raw
    .split(/[^a-zA-Z0-9]+/)
    .filter(Boolean)
    .map((word) => word[0].toUpperCase() + word.slice(1))
    .join("");
}

export interface OperationBuildInput {
  serviceId: string;
  domain: string;
  declarations: readonly OperationDeclaration[];
  contracts: readonly OperationContractEntry[];
  routes: readonly RouteEntry[];
  mounts: readonly string[];
  /** components.schemas 写入面（输入/输出组件 schema）。 */
  schemas: Record<string, unknown>;
}

/**
 * 操作契约 → OAS3 path items（含 path 参数 / requestBody / responses）。
 * 四轴对账见本节头注；任一失败抛 `OpenapiDocError`（生成器 fail-closed）。
 */
export function buildOperationPaths(
  input: OperationBuildInput,
): Record<string, Record<string, Record<string, unknown>>> {
  const { serviceId, domain, declarations, contracts, routes, mounts, schemas } = input;
  if (declarations.length === 0) return {};

  const contractById = new Map<string, OperationContractEntry>();
  for (const contract of contracts) {
    const id =
      typeof contract.name?.raw === "string" ? contract.name.raw.trim() : "";
    if (!id) {
      throw new OpenapiDocError(
        `[openapi] ${serviceId} 生成契约条目缺 name.raw（contracts.json 损坏）`,
      );
    }
    if (contractById.has(id)) {
      throw new OpenapiDocError(
        `[openapi] ${serviceId} 生成契约操作 id 重复: ${id}`,
      );
    }
    contractById.set(id, contract);
  }

  const implemented = implementedEndpoints(routes, mounts);
  const declaredIds = new Set<string>();
  const paths: Record<string, Record<string, Record<string, unknown>>> = {};

  for (const entry of declarations) {
    const operationId = String(entry.operationId).trim();
    if (declaredIds.has(operationId)) {
      throw new OpenapiDocError(
        `[openapi] ${serviceId} service.json 操作 id 重复: ${operationId}`,
      );
    }
    declaredIds.add(operationId);

    for (const key of INLINE_SCHEMA_KEYS) {
      if (entry[key] !== undefined) {
        throw new OpenapiDocError(
          `[openapi] ${serviceId}/${operationId} 内联 ${key}：操作契约 MUST 只引用生成契约` +
            `（字段真源 = Service 后端 Rust DTO；禁手工字段副本）`,
        );
      }
    }

    const handler =
      typeof entry.handler === "string" ? entry.handler.trim() : "";
    if (!handler) {
      throw new OpenapiDocError(
        `[openapi] ${serviceId}/${operationId} 缺 handler：操作 MUST 声明组合根执行体键`,
      );
    }

    const outputRef =
      typeof entry.outputContractRef === "string"
        ? entry.outputContractRef.trim()
        : "";
    if (!outputRef) {
      throw new OpenapiDocError(
        `[openapi] ${serviceId}/${operationId} 缺 outputContractRef：无输出契约的操作 MUST NOT 声明为流程操作`,
      );
    }

    if (entry.inputContractRef !== undefined) {
      const inputRef =
        typeof entry.inputContractRef === "string"
          ? entry.inputContractRef.trim()
          : "";
      if (!inputRef) {
        throw new OpenapiDocError(
          `[openapi] ${serviceId}/${operationId} inputContractRef 为空（存在即 MUST 为非空引用）`,
        );
      }
    }

    const confirmation = entry.confirmation ?? "none";
    if (confirmation !== "none" && confirmation !== "explicit") {
      throw new OpenapiDocError(
        `[openapi] ${serviceId}/${operationId} confirmation 非法: ${JSON.stringify(confirmation)}`,
      );
    }

    const endpointRaw =
      typeof entry.endpoint === "string" ? entry.endpoint.trim() : "";
    if (!endpointRaw) {
      throw new OpenapiDocError(
        `[openapi] ${serviceId}/${operationId} 缺 endpoint：操作声明 MUST 给出 HTTP 端点`,
      );
    }
    const { method, path: relPath } = parseOperationEndpoint(
      endpointRaw,
      serviceId,
      operationId,
    );

    // ① 声明 → 生成契约 id 闭合
    const contract = contractById.get(operationId);
    if (!contract) {
      throw new OpenapiDocError(
        `[openapi] ${serviceId}/${operationId} 缺生成契约（contracts.json 无该 operationId）` +
          `（重生成：cargo run -p alioth-gen --bin operation-contracts -- <service-dir>）`,
      );
    }

    // ② 生成契约 ↔ 声明逐字一致（生成物陈旧即红）
    const contractEndpoint =
      typeof contract.endpoint === "string"
        ? normalizeRoutePath(contract.endpoint.trim())
        : "";
    if (contractEndpoint !== relPath) {
      throw new OpenapiDocError(
        `[openapi] ${serviceId}/${operationId} 生成契约 endpoint 与声明不一致: ` +
          `contracts.json=${JSON.stringify(contractEndpoint)} service.json=${JSON.stringify(relPath)}（重生成契约）`,
      );
    }
    if ((contract.handler ?? "") !== handler) {
      throw new OpenapiDocError(
        `[openapi] ${serviceId}/${operationId} 生成契约 handler 与声明不一致: ` +
          `contracts.json=${JSON.stringify(contract.handler ?? null)} service.json=${JSON.stringify(handler)}`,
      );
    }
    if (contract.service !== undefined && contract.service !== null && contract.service !== serviceId) {
      throw new OpenapiDocError(
        `[openapi] ${serviceId}/${operationId} 生成契约 service 归属不一致: ${JSON.stringify(contract.service)}`,
      );
    }

    // ③ 声明端点 MUST 有实现
    const docPath = docPathFor(relPath, mounts as string[]);
    if (docPath === undefined) {
      throw new OpenapiDocError(
        `[openapi] ${serviceId}/${operationId} 端点挂载前缀不可唯一归因（挂载面: ${mounts.join(", ") || "无"}）: ${relPath}`,
      );
    }
    const endpointKey = `${method} ${normalizeRouteTemplate(docPath)}`;
    if (!implemented.has(endpointKey)) {
      throw new OpenapiDocError(
        `[openapi] ${serviceId}/${operationId} 端点无实现（悬空端点）: ${method.toUpperCase()} ${docPath}`,
      );
    }

    // ④ 组件 schema（字段集来自生成契约，本处零字段副本）
    const inputFields = Array.isArray(contract.inputs) ? contract.inputs : [];
    const outputFields = Array.isArray(contract.outputs) ? contract.outputs : [];
    const pascal = pascalCase(operationId);
    const inputSchemaName = `Operation${pascal}Input`;
    const outputSchemaName = `Operation${pascal}Output`;
    for (const name of [inputSchemaName, outputSchemaName]) {
      if (schemas[name] !== undefined) {
        throw new OpenapiDocError(
          `[openapi] ${serviceId}/${operationId} 组件 schema 名冲突: ${name}（operationId MUST 在 NS 内唯一）`,
        );
      }
    }
    if (inputFields.length > 0) {
      schemas[inputSchemaName] = operationObjectSchema(inputFields);
    }
    schemas[outputSchemaName] = operationObjectSchema(outputFields);

    const summary =
      (typeof entry.purpose === "string" && entry.purpose.trim()) ||
      contract.description ||
      operationId;
    const op: Record<string, unknown> = {
      summary,
      operationId,
      tags: [domain],
      security: [{ ssoOAuth2: [scopeForDocPath(docPath, method)] }],
      responses: {
        "200": {
          description: "OK",
          content: {
            "application/json": {
              schema: { $ref: `#/components/schemas/${outputSchemaName}` },
            },
          },
        },
        "400": { description: "Validation error" },
        "401": { description: "Unauthorized" },
        "403": { description: "Forbidden (NGAC deny or SCOPE_INSUFFICIENT)" },
        "404": { description: "Not found" },
        "429": { description: "Rate limited / quota exceeded" },
      },
    };
    const params = pathParameters(docPath);
    if (params.length > 0) op.parameters = params;
    if (inputFields.length > 0) {
      op.requestBody = {
        required: true,
        content: {
          "application/json": {
            schema: { $ref: `#/components/schemas/${inputSchemaName}` },
          },
        },
      };
    }

    const pathItem = paths[docPath] ?? (paths[docPath] = {});
    if (pathItem[method] !== undefined) {
      throw new OpenapiDocError(
        `[openapi] ${serviceId}/${operationId} 同端点重复声明: ${method.toUpperCase()} ${docPath}`,
      );
    }
    pathItem[method] = op;
  }

  // ① 反向：孤儿契约（生成物多出未声明操作 = 声明面/产物漂移）
  for (const id of contractById.keys()) {
    if (!declaredIds.has(id)) {
      throw new OpenapiDocError(
        `[openapi] ${serviceId} 生成契约含未声明操作（孤儿契约）: ${id}` +
          `（补 service.json 声明或重生成契约）`,
      );
    }
  }

  return paths;
}

/// 动作清单已生成的同 path×method 条目合并：操作契约补 requestBody/responses，
/// 同 `(in, name)` 的 parameter 以操作契约（生成面）为准，其余动作目录手工参数**保留**
/// （任务边界：不动动作目录声明；禁止整组丢弃）。
function mergeOperationOp(
  existing: Record<string, unknown> | undefined,
  op: Record<string, unknown>,
): Record<string, unknown> {
  if (existing === undefined) return op;
  const merged: Record<string, unknown> = { ...op };
  const existingParams = Array.isArray(existing.parameters)
    ? (existing.parameters as Array<Record<string, unknown>>)
    : undefined;
  if (existingParams === undefined) return merged;
  const opParams = Array.isArray(op.parameters)
    ? (op.parameters as Array<Record<string, unknown>>)
    : [];
  const byKey = new Map<string, Record<string, unknown>>();
  const keyOf = (param: Record<string, unknown>): string =>
    `${String(param.in ?? "?")}:${String(param.name ?? "?")}`;
  for (const param of existingParams) byKey.set(keyOf(param), param);
  for (const param of opParams) byKey.set(keyOf(param), param);
  merged.parameters = [...byKey.values()];
  return merged;
}

/// 动作型端点（非 CRUD）→ OAS3 path。声明源：`Pre-Proc/{ns}/openapi-actions.json`
/// （格式见 WZ openapi-actions.json 头注）。
/// 每个动作按 PEP 同规则推导 scope（见 `scopeForDocPath`；清单 `scope` 字段已退役——
/// 禁第二份推导）；`direction: "outbound"` 的动作（WZ → 第三方）不生成平台 paths，
/// 归入返回值 `outbound` 供文档 `x-outbound-contracts` 段；根路径 `''` = 服务根。
function buildActionPaths(
  serviceId: string,
  actions: ActionItem[],
): { paths: Record<string, unknown>; outbound: ActionItem[] } {
  const paths: Record<string, unknown> = {};
  const outbound: ActionItem[] = [];
  for (const a of actions || []) {
    if (a.direction === "outbound") {
      // provider 必填（fail-closed）：无 provider 的出向契约无法与任何适配器面互判，
      // 是一份无人可实现的声明 —— 宁可生成失败，不产出幽灵契约。
      const provider = (a.provider ?? "").trim();
      if (!PROVIDER_SLUG_RE.test(provider)) {
        throw new OpenapiDocError(
          `openapi-actions: ${serviceId} 出向条目 MUST 声明 slug 形态的 provider` +
            `（派发键 = Ext-adapter/<ext> 目录代号）: ` +
            `${a.operationId || a.path || "(unnamed)"} 实得 ${JSON.stringify(a.provider ?? null)}`,
        );
      }
      outbound.push({ ...a, provider });
      continue;
    }
    const method = (a.method || "post").toLowerCase();
    const rel = a.path || "";
    if (rel !== "" && !rel.startsWith("/")) {
      throw new OpenapiDocError(
        `openapi-actions: ${serviceId} 动作路径必须以 / 开头: ${rel}`,
      );
    }
    const full =
      rel === ""
        ? `/api/service/${serviceId}`
        : `/api/service/${serviceId}${rel}`;
    const scope = scopeForDocPath(full, method);
    const responses: Record<string, unknown> = {
      "200": { description: "OK" },
      "400": { description: "Validation error" },
      "401": { description: "Unauthorized" },
      "403": { description: "Forbidden (NGAC deny or SCOPE_INSUFFICIENT)" },
      "404": { description: "Not found" },
      "429": { description: "Rate limited / quota exceeded" },
    };
    const op: Record<string, unknown> = {
      summary: a.summary || `${a.operationId || rel || "(root)"} (action)`,
      operationId:
        a.operationId ||
        `${method}-${(rel || "root").replace(/[^a-zA-Z0-9]+/g, "-")}`,
      security: [{ ssoOAuth2: [scope] }],
      responses,
    };
    if (a.parameters?.length) op.parameters = a.parameters;
    if (a.requestBody) {
      op.requestBody = {
        required: true,
        content: { "application/json": { schema: a.requestBody } },
      };
    }
    paths[full] = { [method]: op };
  }
  return { paths, outbound };
}

function buildPaths(
  root: string,
  serviceId: string,
  entities: Record<string, unknown>[],
  ns: string,
): {
  paths: Record<string, unknown>;
  schemas: Record<string, unknown>;
  routes: RouteEntry[];
  mounts: string[];
} {
  const paths: Record<string, unknown> = {};
  const schemas: Record<string, unknown> = {};
  // handler 实有路由（**结构化**：作用域感知）——实体 CRUD 判定 + 兜底路径生成的真相源。
  // key = 挂载相对路径（实体段判定），value = 文档路径 + **实有方法集**
  // （方法集供实体 CRUD 展开做方法级判定——只生成 handler 真实注册的方法，
  //  避免「集合端点存在即生成全 CRUD」的幽灵端点；2026-11-08 CT 运行态探针实证 15 条 404）。
  const routes = collectHandlerRouteEntries(root, ns, serviceId);
  const mounts = collectServiceMounts(root, ns, serviceId, routes);
  const routePaths = new Map<
    string,
    { docPath: string; methods: Set<string> }
  >();
  for (const r of routes) {
    const docPath = docPathFor(r.path, mounts);
    // 不可判定的相对条目（0/多挂载）⇒ 不落文档（MUST NOT 合成幽灵路径）
    if (docPath === undefined) continue;
    const key = mountRelative(r.path);
    const existing = routePaths.get(key);
    if (existing === undefined) {
      routePaths.set(key, { docPath, methods: new Set(r.methods) });
    } else {
      for (const m of r.methods) existing.methods.add(m);
    }
  }
  const unattributed = routes.filter(
    (r) => docPathFor(r.path, mounts) === undefined,
  );
  if (unattributed.length > 0) {
    console.warn(
      `[openapi] 跳过相对路由（挂载前缀不可唯一归因：${mounts.length === 0 ? "无挂载字面量" : mounts.join(", ")}）: ${serviceId} ${unattributed.map((r) => normalizeRoutePath(r.path)).join(", ")}`,
    );
  }
  for (const ent of entities) {
    const name: string = typeof ent.name === "string" ? ent.name : "";
    if (!name) continue;
    // exposeCrud === false：handler 为自定义端点（根 POST + /list + /{id} 等），
    // 实体不暴露标准 CRUD 五路径（动作已在 openapi-actions.json 声明）→ 跳过。
    if (ent.exposeCrud === false) continue;
    // routeSegment：显式资源路径段（handler web::resource 段），缺省 kebab(实体名)。
    const hasRouteSegment = typeof ent.routeSegment === "string";
    const segment: string = hasRouteSegment
      ? (ent.routeSegment as string)
      : pascalToKebab(name);
    // 交叉校验：**结构化实有路由**必须含该实体的集合端点（挂载相对 `/seg`；
    // 作用域感知——`web::scope("/seg")` + 内层 `.route("")` 形态同样命中；
    // change `fix-openapi-doc-coverage`）。
    let crudMatch: { docPath: string; methods: Set<string> } | undefined;
    let crudKey: string | undefined;
    if (routePaths.size > 0) {
      crudMatch = routePaths.get(`/${segment}`);
      if (crudMatch !== undefined) crudKey = `/${segment}`;
      if (crudMatch === undefined && !hasRouteSegment) {
        // 复数 fallback：crud_routes 常用复数资源段（stock-ledgers / ownership-records），
        // 实体名单数（stock_ledger / ownership_record）无显式 routeSegment 时自动匹配。
        const pluralCandidates = [
          `${segment}s`,
          `${segment}es`,
          segment.endsWith("y") ? `${segment.slice(0, -1)}ies` : "",
        ].filter(Boolean);
        for (const cand of pluralCandidates) {
          const hit = routePaths.get(`/${cand}`);
          if (hit !== undefined) {
            crudMatch = hit;
            crudKey = `/${cand}`;
            (ent as Record<string, unknown>).routeSegment = cand;
            break;
          }
        }
      }
      if (crudMatch === undefined) {
        if (hasRouteSegment) {
          // 显式声明必须正确（fail-closed）
          throw new OpenapiDocError(
            `[openapi] 交叉校验失败: ${serviceId} 实体 "${name}" routeSegment "${segment}" 与 handler 注册不符`,
          );
        }
        // 无显式声明且 kebab 无集合端点 → 该实体无标准 CRUD handler，
        // 跳过 CRUD 路径生成（实有自定义端点由下方兜底路径覆盖；杜绝幽灵路径）
        console.warn(
          `[openapi] 跳过实体 CRUD: ${serviceId} "${name}"（结构化路由无 "/${segment}" 集合端点；如确有 CRUD 请补 routeSegment）`,
        );
        continue;
      }
    } else {
      // 无任何可判定的结构化路由（或全为不可判定的相对条目）⇒ 不可据 serviceId 合成
      // 集合端点（MUST NOT 用 serviceId 合成挂载段——实测 `wechat-pay` 被记成
      // `bv-local-payment/…`）：跳过并由 coverage / surface-drift 门禁点名。
      console.warn(
        `[openapi] 跳过实体 CRUD: ${serviceId} "${name}"（无结构化路由可定位集合端点）`,
      );
      continue;
    }
    const entity = (ent.routeSegment as string) || segment;
    const base = crudMatch.docPath;
    // 方法级判定（2026-11-08）：只生成 handler **真实注册**的方法；
    // 集合/单条端点均须逐方法核对，未注册即不落文档（交由兜底段按实有路由补全）。
    const collectionMethods = crudMatch.methods;
    const itemPath = crudKey === undefined ? undefined : `${crudKey}/{id}`;
    const itemMethods =
      itemPath === undefined ? undefined : routePaths.get(itemPath)?.methods;
    const schemaRef = `#/components/schemas/${name}`;
    // scope 由**最终文档路径**派生（PEP 同规则）——挂载段与 serviceId 不同名时
    // （实测 CT `/service/bin-locations`）不能由实体名直接拼。
    const scopes = {
      read: scopeForDocPath(base, "get"),
      create: scopeForDocPath(base, "post"),
      update: scopeForDocPath(base, "put"),
      delete: scopeForDocPath(base, "delete"),
    };

    // 列表 + 创建（集合端点）——**逐方法**按实有注册生成（未注册 = 不落文档）
    const collectionOps: Record<string, unknown> = {};
    if (collectionMethods.has("get")) {
      collectionOps.get = {
        summary: `List ${name}`,
        operationId: `list-${entity}`,
        security: [{ ssoOAuth2: [scopes.read] }],
        parameters: [
          {
            name: "page",
            in: "query",
            schema: { type: "integer", default: 1 },
          },
          {
            name: "page_size",
            in: "query",
            schema: { type: "integer", default: 20, maximum: 100 },
          },
          { name: "sort", in: "query", schema: { type: "string" } },
          { name: "search", in: "query", schema: { type: "string" } },
        ],
        responses: {
          "200": {
            description: "OK",
            content: {
              "application/json": {
                schema: {
                  type: "object",
                  properties: {
                    data: { type: "array", items: { $ref: schemaRef } },
                    total: { type: "integer" },
                    page: { type: "integer" },
                    page_size: { type: "integer" },
                  },
                },
              },
            },
          },
          "401": { description: "Unauthorized" },
          "403": { description: "Forbidden (NGAC deny or SCOPE_INSUFFICIENT)" },
          "429": { description: "Rate limited / quota exceeded" },
        },
      };
    }
    if (collectionMethods.has("post")) {
      collectionOps.post = {
        summary: `Create ${name}`,
        operationId: `create-${entity}`,
        security: [{ ssoOAuth2: [scopes.create] }],
        requestBody: {
          required: true,
          content: { "application/json": { schema: { $ref: schemaRef } } },
        },
        responses: {
          "201": { description: "Created" },
          "400": { description: "Validation error" },
          "401": { description: "Unauthorized" },
          "403": { description: "Forbidden (NGAC deny or SCOPE_INSUFFICIENT)" },
          "429": { description: "Rate limited / quota exceeded" },
        },
      };
    }
    if (Object.keys(collectionOps).length > 0) paths[base] = collectionOps;

    // 单条端点（`{base}/{id}`）——同样逐方法核对；路径形状不匹配真实注册
    // （如 `/tasks/{kind}/{id}`）时不合成（由兜底段按实有路由落文档）
    const item = `${base}/{id}`;
    const itemOps: Record<string, unknown> = {};
    if (itemMethods?.has("get")) {
      itemOps.get = {
        summary: `Get ${name} by id`,
        operationId: `get-${entity}`,
        security: [{ ssoOAuth2: [scopes.read] }],
        parameters: [
          {
            name: "id",
            in: "path",
            required: true,
            schema: { type: "integer" },
          },
        ],
        responses: {
          "200": {
            description: "OK",
            content: { "application/json": { schema: { $ref: schemaRef } } },
          },
          "401": { description: "Unauthorized" },
          "403": { description: "Forbidden (NGAC deny or SCOPE_INSUFFICIENT)" },
          "404": { description: "Not found" },
          "429": { description: "Rate limited / quota exceeded" },
        },
      };
    }
    if (itemMethods?.has("put")) {
      itemOps.put = {
        summary: `Update ${name}`,
        operationId: `update-${entity}`,
        security: [{ ssoOAuth2: [scopes.update] }],
        parameters: [
          {
            name: "id",
            in: "path",
            required: true,
            schema: { type: "integer" },
          },
        ],
        requestBody: {
          required: true,
          content: { "application/json": { schema: { $ref: schemaRef } } },
        },
        responses: {
          "200": { description: "OK" },
          "400": { description: "Validation error" },
          "401": { description: "Unauthorized" },
          "403": { description: "Forbidden (NGAC deny or SCOPE_INSUFFICIENT)" },
          "404": { description: "Not found" },
          "429": { description: "Rate limited / quota exceeded" },
        },
      };
    }
    if (itemMethods?.has("delete")) {
      itemOps.delete = {
        summary: `Delete ${name}`,
        operationId: `delete-${entity}`,
        security: [{ ssoOAuth2: [scopes.delete] }],
        parameters: [
          {
            name: "id",
            in: "path",
            required: true,
            schema: { type: "integer" },
          },
        ],
        responses: {
          "204": { description: "No content" },
          "401": { description: "Unauthorized" },
          "403": { description: "Forbidden (NGAC deny or SCOPE_INSUFFICIENT)" },
          "404": { description: "Not found" },
          "429": { description: "Rate limited / quota exceeded" },
        },
      };
    }
    if (Object.keys(itemOps).length > 0) paths[item] = itemOps;
  }
  return { paths, schemas, routes, mounts };
}

export function generate(
  namespace: string,
  opts: GenerateOptions = {},
): OpenapiDoc {
  const root = opts.root ?? REPO_ROOT;
  const servicesDir = gatewaySourcesKindDir(root, namespace, "Services");
  let serviceDirs: string[] = [];
  try {
    serviceDirs = readdirSync(servicesDir, { withFileTypes: true })
      .filter((d) => d.isDirectory())
      .map((d) => d.name);
  } catch {
    throw new OpenapiDocError(
      `[openapi] services dir not found: ${servicesDir}`,
    );
  }

  const paths: Record<string, unknown> = {};
  const schemas: Record<string, unknown> = {};
  const tags: Set<string> = new Set();
  // 逐 service 的实有路由（CRUD/动作覆盖不到者 → 兜底落文档，见下方 AUTO_PATHS 段）
  const serviceRoutes: {
    serviceId: string;
    domain: string;
    routes: RouteEntry[];
    mounts: string[];
  }[] = [];
  // 流程操作声明（service.json#services[] + 生成契约产物；处理后见下方 OPERATIONS 段）
  const serviceOperations: {
    serviceId: string;
    domain: string;
    declarations: OperationDeclaration[];
    contracts: OperationContractEntry[];
    routes: RouteEntry[];
    mounts: string[];
  }[] = [];
  for (const sid of serviceDirs.sort()) {
    const sf = join(servicesDir, sid, "service.json");
    let meta: {
      ontology?: { entities?: Record<string, unknown>[] };
      domain?: string;
      services?: unknown;
    };
    try {
      meta = JSON.parse(readFileSync(sf, "utf-8")) as typeof meta;
    } catch {
      continue; // 无 service.json 的目录跳过
    }
    const entities = meta.ontology?.entities || [];
    const domain = meta.domain || sid;
    tags.add(domain);
    const built = buildPaths(root, sid, entities, namespace);
    Object.assign(paths, built.paths);
    Object.assign(schemas, built.schemas);
    serviceRoutes.push({
      serviceId: sid,
      domain,
      routes: built.routes,
      mounts: built.mounts,
    });
    const declarations = declaredOperations(meta.services);
    if (declarations.length > 0) {
      serviceOperations.push({
        serviceId: sid,
        domain,
        declarations,
        contracts: readOperationContracts(root, namespace, sid),
        routes: built.routes,
        mounts: built.mounts,
      });
    }
  }

  // 动作型端点（openapi-actions.json，跨 service 清单）
  const actionFile = join(root, "Pre-Proc", namespace, "openapi-actions.json");
  const outboundContracts: ActionItem[] = [];
  try {
    const actionsDoc = JSON.parse(readFileSync(actionFile, "utf-8")) as {
      actions?: ActionEntry[];
    };
    for (const entry of actionsDoc.actions || []) {
      // 交叉校验（fail-closed）：inbound 动作路径必须出现在 handler 源码
      const mismatches = crossCheckActionPaths(
        root,
        namespace,
        entry.service,
        entry.items || [],
      );
      if (mismatches.length > 0) {
        throw new OpenapiDocError(
          `[openapi] 交叉校验失败: ${entry.service} 动作路径与 handler 注册不符: ${mismatches.join(", ")}`,
        );
      }
      const built = buildActionPaths(entry.service, entry.items || []);
      Object.assign(paths, built.paths);
      outboundContracts.push(...built.outbound);
    }
  } catch (e) {
    if (e instanceof OpenapiDocError) throw e;
    if ((e as NodeJS.ErrnoException).code !== "ENOENT") {
      const msg = e instanceof Error ? e.message : String(e);
      throw new OpenapiDocError(
        `[openapi] actions manifest error: ${actionFile}: ${msg}`,
      );
    }
    // 无 manifest → 跳过（仅 CRUD 文档）
  }

  // ── 流程操作契约（change `add-framework-operation-contracts` 任务 1.2）───────
  // 声明面（service.json#services[] 的 operationId 条目）→ 生成契约（contracts.json）
  // → OAS3 path（path 参数 / requestBody / responses）。四轴对账与字段真源见
  // `buildOperationPaths` 头注；本段 MUST 在兜底段之前落 path×method（兜底只补缺口）。
  for (const entry of serviceOperations) {
    const built = buildOperationPaths({
      serviceId: entry.serviceId,
      domain: entry.domain,
      declarations: entry.declarations,
      contracts: entry.contracts,
      routes: entry.routes,
      mounts: entry.mounts,
      schemas,
    });
    for (const [full, ops] of Object.entries(built)) {
      const existing =
        (paths[full] as Record<string, Record<string, unknown>> | undefined) ??
        {};
      for (const [method, op] of Object.entries(ops)) {
        existing[method] = mergeOperationOp(existing[method], op);
      }
      paths[full] = existing;
    }
  }

  // ── 实有路由兜底（change `fix-openapi-doc-coverage`）───────────────────────
  // CRUD 标准端点与 `openapi-actions.json` 声明之外，**其余实有路由**一律落文档
  // （§1.2「全量开放候选」口径；MUST NOT 静默跳过）。文档路径 = `/api` + 注册路径全形
  // （`docPathFor`，挂载段原样保留——实测 CT `/service/bin-locations`）；scope 按 PEP
  // 同规则由文档路径派生（`scopeForDocPath`，由 conformance 测试对账）；非 PEP 映射面
  // 动词（head/options/trace/connect）**不生成**——PEP 对其要求不可授予的 `access:{rt}`，
  // 生成即制造不可用契约。已被 CRUD/动作声明的 path×method 不覆盖。
  for (const { serviceId, domain, routes, mounts } of serviceRoutes) {
    for (const route of routes) {
      const rel = normalizeRoutePath(route.path);
      const full = docPathFor(rel, mounts);
      // 不可判定的相对条目（0/多挂载）⇒ 不落文档（MUST NOT 用 serviceId 合成）
      if (full === undefined) continue;
      const ops =
        (paths[full] as Record<string, Record<string, unknown>> | undefined) ??
        {};
      for (const method of route.methods) {
        if (!PEP_METHOD_VERBS.has(method) || ops[method] !== undefined) {
          continue;
        }
        const slug = (rel === "" ? "root" : rel.replace(/[^a-zA-Z0-9]+/g, "-"))
          .replace(/^-+|-+$/g, "")
          .toLowerCase();
        ops[method] = {
          summary: `${method.toUpperCase()} ${rel === "" ? "(service root)" : rel}`,
          operationId: `${method}-${serviceId}-${slug}`,
          tags: [domain],
          security: [{ ssoOAuth2: [scopeForDocPath(full, method)] }],
          responses: {
            "200": { description: "OK" },
            "400": { description: "Validation error" },
            "401": { description: "Unauthorized" },
            "403": {
              description: "Forbidden (NGAC deny or SCOPE_INSUFFICIENT)",
            },
            "404": { description: "Not found" },
            "429": { description: "Rate limited / quota exceeded" },
          },
        };
      }
      if (Object.keys(ops).length > 0) paths[full] = ops;
    }
  }
  return {
    openapi: "3.0.3",
    info: {
      title: `${namespace} OpenAPI`,
      version: "1.0.0",
      description:
        "AliothStudio 开放 API（openapi-external-access）。认证：先经 POST /auth/token " +
        "(client_credentials) 或 POST /auth/authenticate (API Key) 获取 Bearer JWT，" +
        "再携带 Authorization: Bearer <token> 调用。每个端点标注所需 scope（read/create/update/delete:{entity}），" +
        "scope 不足返回 403 SCOPE_INSUFFICIENT；限流超限返回 429。",
    },
    servers: [{ url: "/" }],
    tags: [...tags].map((t) => ({ name: t })),
    paths,
    ...(outboundContracts.length > 0
      ? { "x-outbound-contracts": outboundContracts }
      : {}),
    components: {
      schemas,
      securitySchemes: {
        ssoOAuth2: {
          type: "oauth2",
          flows: {
            clientCredentials: {
              tokenUrl: "/api/auth/token",
              scopes: {},
            },
          },
        },
      },
    },
  };
}
