/**
 * git 子进程环境（生产侧唯一实现）：剥离仓库定位变量。
 *
 * 为什么：hook 上下文（pre-commit/pre-push）会导出 `GIT_DIR`/`GIT_INDEX_FILE`，优先级**高于**
 * `-C`/`cwd`；凡「按显式路径解析某个仓」的调用都会被劫持到发起仓（2026-10-15 实测：
 * `git -C <nsRepo> config` 误读发起仓；2026-11-08 实测：夹具提交落真仓 main 并推送真远端）。
 *
 * 边界：**面 = 按路径解析的外仓/夹具**。故意消费继承索引的模块（如 `staged-source.ts` 读
 * `:path` 暂存面）MUST NOT 使用本函数——它们要的正是发起仓的 `GIT_INDEX_FILE`。
 */
export function gitSubprocessEnv(): NodeJS.ProcessEnv {
  return Object.fromEntries(
    Object.entries(process.env).filter(([k]) => !k.startsWith("GIT_")),
  );
}
