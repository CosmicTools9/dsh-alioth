/**
 * sql-ident-tokens.ts — SQL 标识符/标点 token 化（词法状态机，共享）
 *
 * 用途：门禁在**已切分的 SQL 语句**上做关键字/标识符判定时，需要引号感知的 token 流。
 * 禁止用正则模拟（`"quoted"`、`--`/`/*` 注释、`::`、字符串字面量都会让正则误命中）。
 *
 * 语义：空白与注释丢弃；字符串字面量压成 `'`；双引号标识符去引号保留内容；
 * `::` 与 `. , ( ) * ;` 单 token；其余按 `[A-Za-z0-9_$-]` 连续段取 token。
 * 大小写不归一（调用方按需 `toUpperCase()` / `toLowerCase()`）。
 *
 * 消费者：`check-ns-sql-schema-qualified.ts`、`check-ns-schema-allowlist.ts`。
 */
export function sqlTokens(sql: string): string[] {
  const toks: string[] = [];
  let i = 0;
  const n = sql.length;
  while (i < n) {
    const c = sql[i];
    if (/\s/.test(c)) {
      i++;
      continue;
    }
    if (c === "-" && sql[i + 1] === "-") {
      while (i < n && sql[i] !== "\n") i++;
      continue;
    }
    if (c === "/" && sql[i + 1] === "*") {
      i += 2;
      while (i < n && !(sql[i] === "*" && sql[i + 1] === "/")) i++;
      i += 2;
      continue;
    }
    if (c === "'") {
      i++;
      while (i < n && sql[i] !== "'") i += sql[i] === "\\" ? 2 : 1;
      i++;
      toks.push("'");
      continue;
    }
    if (c === '"') {
      let j = i + 1;
      let id = "";
      while (j < n && sql[j] !== '"') {
        id += sql[j];
        j++;
      }
      toks.push(id);
      i = j + 1;
      continue;
    }
    if (c === ":" && sql[i + 1] === ":") {
      toks.push("::");
      i += 2;
      continue;
    }
    if (
      c === "." ||
      c === "," ||
      c === "(" ||
      c === ")" ||
      c === "*" ||
      c === ";"
    ) {
      toks.push(c);
      i++;
      continue;
    }
    if (/[A-Za-z0-9_$-]/.test(c)) {
      let j = i;
      let id = "";
      while (j < n && /[A-Za-z0-9_$-]/.test(sql[j])) {
        id += sql[j];
        j++;
      }
      toks.push(id);
      i = j;
      continue;
    }
    i++;
  }
  return toks;
}
