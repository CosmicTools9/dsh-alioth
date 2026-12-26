/**
 * openapi-composition.ts — ns 组合根挂载归因（单一实现）
 *
 * 用途：per-service OAS3 产物**不承载**组合根挂载面（规约 `OPENAPI_SPEC.md` §5），
 * 但实有路由可能由 ns 组合根（`Pre-Proc/{ns}/gateway-host/src`）装配 —— 典型形态：
 *
 * ```rust
 * fn configure_wechat_pay(cfg: &mut web::ServiceConfig) {
 *     cfg.service(
 *         web::scope(wechat_pay_adapter::ingress::SCOPE)
 *             .configure(wechat_pay_adapter::ingress::configure)
 *             .configure(cosmic_tools_service_bv_local_payment::wechat_pay::register),
 *     );
 * }
 * ```
 *
 * 本模块把「scope 常量求解 → mount」与「该 scope 下配置的 crate → 归属 service」抽成
 * 单一实现，供两个门禁同源消费：
 * - `check-openapi-doc-coverage.ts`：相对字面量归因放行并打印（不落基线）；
 * - `check-openapi-surface-drift.ts`：A 轴跳过组合根归因的声明端点。
 *
 * 刻意不依赖生成器：判定面（字面量段序列）与生成器（作用域前缀合成）保持独立。
 */

import { existsSync, readdirSync, readFileSync, realpathSync } from "node:fs";
import { dirname, join } from "node:path";

import { normalizeRoutePath } from "./openapi-doc";

/**
 * 组合根挂载扫描（**只读**：`Pre-Proc/{ns}/gateway-host/src`）：把在 ns 组合根装配的
 * `/service/{x}` scope 与其 `.configure(<crate>::…)` 目标一并取出。
 * 用于归因「挂载源不在 service 源集」的路由（实测 CT `/service/wechat-pay`：
 * scope 常量来自适配器 `ingress::SCOPE`，路由由 `…::wechat_pay::register` 相对注册）。
 */
export function compositionRootMounts(
  root: string,
  ns: string,
): Array<{ mount: string; crates: string[] }> {
  const dir = join(root, "Pre-Proc", ns, "gateway-host", "src");
  if (!existsSync(dir)) return [];
  let text = "";
  const walk = (d: string): void => {
    for (const e of readdirSync(d, { withFileTypes: true })) {
      const p = join(d, e.name);
      if (e.isDirectory()) walk(p);
      else if (e.name.endsWith(".rs")) text += readFileSync(p, "utf8");
    }
  };
  walk(dir);
  const constScopes = adapterScopeConsts(root);
  const resolveConst = (path: string): string | undefined => {
    const direct = constScopes.byPath.get(path);
    if (direct !== undefined) return direct;
    const tail = path.split("::").slice(-2).join("::");
    const byTail = constScopes.byPath.get(tail);
    if (byTail !== undefined) return byTail;
    return constScopes.unique;
  };
  const out: Array<{ mount: string; crates: string[] }> = [];
  const scopeRe =
    /\.service\(\s*(?:(?:actix_web::)?web::)?scope\(\s*(?:"([^"]+)"|([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*::SCOPE))/g;
  for (const m of text.matchAll(scopeRe)) {
    const literal = m[1];
    const constPath = m[2];
    const mount = literal ?? (constPath ? resolveConst(constPath) : undefined);
    if (mount === undefined) continue;
    const start = (m.index ?? 0) + m[0].length;
    const tail = text.slice(start, start + 4000);
    const crates = [
      ...tail.matchAll(
        /\.configure\(\s*([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)+)/g,
      ),
    ].map((x) => x[1] as string);
    out.push({ mount: normalizeRoutePath(mount), crates });
  }
  return out;
}

/** 适配器 `pub const SCOPE: &str = "…"` 取值（`Ext-adapter/<adapter>/backend/src`；按限定路径末段匹配）。 */
function adapterScopeConsts(root: string): {
  byPath: Map<string, string>;
  unique?: string;
} {
  const byPath = new Map<string, string>();
  const values: string[] = [];
  // ns 仓的 `Ext-adapter/<adapter>` 可能只是空占位（适配器源归平台仓的 `Ext-adapter/`）：
  // 两处都扫，先命中者为准（同 adapter 名不重复计值）。
  const bases: string[] = [join(root, "Ext-adapter")];
  try {
    const platform = dirname(realpathSync(join(root, "scripts")));
    const alt = join(platform, "Ext-adapter");
    if (!bases.includes(alt)) bases.push(alt);
  } catch {
    /* scripts 非软链或不存在 ⇒ 仅扫本仓 */
  }
  const seenAdapters = new Set<string>();
  for (const base of bases.filter((b) => existsSync(b))) {
    for (const d of readdirSync(base, { withFileTypes: true })) {
      if (!d.isDirectory() || seenAdapters.has(d.name)) continue;
      const src = join(base, d.name, "backend", "src");
      if (!existsSync(src)) continue;
      seenAdapters.add(d.name);
      let text = "";
      const walk = (p: string): void => {
        for (const e of readdirSync(p, { withFileTypes: true })) {
          const q = join(p, e.name);
          if (e.isDirectory()) walk(q);
          else if (e.name.endsWith(".rs")) text += readFileSync(q, "utf8");
        }
      };
      walk(src);
      const scopeConst = /pub const SCOPE:\s*&str\s*=\s*"([^"]+)"/.exec(text);
      if (scopeConst !== null) {
        const value = scopeConst[1] as string;
        byPath.set(d.name.replace(/-/g, "_") + "::SCOPE", value);
        byPath.set("ingress::SCOPE", value);
        if (!values.includes(value)) values.push(value);
      }
    }
  }
  return values.length === 1
    ? { byPath, unique: values[0] as string }
    : { byPath };
}

/** 组合根挂载中归属指定 service 的前缀（crate 名后缀匹配 `serviceId` 下划线形）。 */
export function compositionMountsForService(
  mounts: Array<{ mount: string; crates: string[] }>,
  serviceId: string,
): string[] {
  const suffix = serviceId.replace(/-/g, "_");
  const out = new Set<string>();
  for (const m of mounts) {
    if (m.crates.some((c) => (c.split("::")[0] ?? "").endsWith(suffix))) {
      out.add(m.mount);
    }
  }
  return [...out];
}
