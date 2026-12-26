/**
 * ns-name.ts — ns 名判据（`^[A-Z][a-zA-Z0-9-]*$`）TS 面唯一常量（2026-10-11 双线收敛）。
 *
 * Rust 面唯一实现 = `Framework/backend/common/src/ns_name.rs`；前端包内副本
 * （CreateAppModal）与 CLI 工具副本（prototype-tool）无法跨面 import，由
 * `scripts/check/check-ns-name-single-source.ts` 运行期断言全面等值锁死。
 * canonical 正本 = `scripts/schema/module.schema.json` 的 namespace pattern。
 */
export const NS_NAME_PATTERN_SOURCE = '^[A-Z][a-zA-Z0-9-]*$';
export const NS_NAME_PATTERN = new RegExp(`^(?:${NS_NAME_PATTERN_SOURCE.slice(1, -1)})$`);

export function isValidNsName(s: string): boolean {
  return NS_NAME_PATTERN.test(s);
}
