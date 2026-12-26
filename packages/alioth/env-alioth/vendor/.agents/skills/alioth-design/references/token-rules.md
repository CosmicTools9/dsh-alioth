# Token-aware 样式规则

**MUST — 禁止硬编码非 Token 值。验证：`node scripts/check/extract-design-tokens.mjs <prototype.html>`**

| 类别     | 允许值（Token）                                                                                                                                      | 禁止（常见漂移）                                  |
| -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------- |
| **颜色** | `hsl(var(--primary))`, `hsl(var(--muted))`, `hsl(var(--card))`, `hsl(var(--border))`, `hsl(var(--background))`, `hsl(var(--foreground))` 等 CSS 变量 | `#3B82F6`, `#F0F0F0`, `rgb(...)`, 任何 hex 硬编码 |
| **间距** | 4pt 网格: 4, 8, 12, 16, 20, 24, 32, 40, 48, 64, 80, 96 (px)                                                                                          | 6, 10, 14, 18, 22, 30, 36, 44, 50px 等            |
| **字号** | 12px (xs/Caption·Badge·时间戳), 14px (正文/表格，正本 `DESIGN_TOKENS.md` §Typography：Body `text-sm` 适用面明写表格), 16px (base), 18px (lg), 20px (页面标题 `text-xl`), 24px (2xl), 36px (4xl), 48px (5xl)                        | 13, 15, 17, 22, 28, 32px                      |
| **字重** | 400 (normal), 500 (medium), 600 (semibold), 700 (bold), 800 (extrabold)                                                                              | 300, 450, 550, 650 等                             |
| **行高** | 1.1, 1.2, 1.3, 1.4 (仅 Display/Hero/标题档；正文 ≥1.5 见正本 §2), 1.5, 1.6                                                                                                                         | 1.15, 1.35, 1.45, 1.7, 1.8                        |
| **圆角** | 4px (sm), 8px (md), 12px (lg), 16px (xl)                                                                                                             | 6, 10, 14, 20, 24px                               |
| **阴影** | `shadow-sm/md/lg/xl/2xl`（对应 `var(--shadow-*)`）                                                                                                   | 自定义 `box-shadow` 值                            |
| **动效** | 缓动 `ease-smooth` / `ease-decelerate` / `ease-accelerate` / `ease-sharp` / `ease-spring`（原型写 `var(--ease-*)`）；时长 `duration-[var(--duration-instant\|quick\|normal\|moderate\|long\|glacial)]`（原型写 `var(--duration-*)`） | 硬编码 `cubic-bezier(...)`、`transition: all 300ms`；与依赖撞名的 `--ease-standard` / `--duration-fast` / `--duration-slow` |
| **悬停档** | `bg-primary-hover` / `bg-destructive-hover` / `bg-success-hover` / `bg-warning-hover` / `bg-info-hover`（原型写 `hsl(var(--success-hover))` 等）                                   | 手写更深的 hex、临时调透明度凑悬停色              |

> 取值真源 = `Framework/frontend/components/src/theme-base.css`；`Framework/frontend/components/tokens.json` 是它的派生导出
> （MUST NOT 手改；`bun scripts/check/check-design-tokens.ts --print-delta` 打印暗色与亮色的实际差异）。

## 选色决策

**同色多 token，按用途选。** 同一个色值对应多个 token 名时（`--background` / `--card` / `--popover` 同为白，
`--secondary` / `--muted` / `--accent` 同值，`--input` 与 `--border` 同值，`--info` 与 `--primary` 同值），
MUST 按语义用途选，MUST NOT 因「颜色一样」而借用——用途分离是为了各自可调，借用会让一次调色波及无关面。

**找不到语义 token 时的升级路径（逐级，不跳级）。**

1. 语义 token：`--primary` 族、`--success` / `--warning` / `--info` / `--destructive` 及其 `-foreground` / `-hover`、`--muted-foreground` 等。
2. 语义不合适：用分类色板 `--categorical-1..8`（一色一类别、无状态语义，图表与色块用）或徽标配对 `--badge-*`。
3. 仍无对应：提交设计确认——新增语义 token 入真源并同批再生成派生物（`MODULE_SPEC.md` §10.0）。确认前 MUST NOT 硬编码；
   品牌一次性色经设计终审后可硬编码，MUST 注明用途与来源。

## 跨侧命名映射（原型别名 ↔ 权威基础 token ↔ 前端 Tailwind 别名）

同一语义在三处有不同名字，**取值来源 MUST 唯一**（权威基础 token）。原型别名 MUST 以 `var()` 引用，MUST NOT 直写值复制
（判据：`bun scripts/check/check-design-token-parity.ts --fail`）。

| 权威基础 token（`DESIGN_TOKENS` §8） | 原型别名（`prototype-base.css`） | 前端 Tailwind `@theme` 别名（`theme-base.css`） |
| --- | --- | --- |
| `--background` | `--bg` | `--color-background` |
| `--foreground` | `--text` | `--color-foreground` |
| `--muted-foreground` | `--text2`、`--muted-fg` | `--color-muted-foreground` |
| `--card` | `--surface` | `--color-card` |
| `--sidebar` | `--sidebar-background` | （无，模块自定义） |
| `--categorical-1..8` | `--chart-1..5`（别名指向 1..5） | `--color-*` 由 `@theme` 派生 |

> 两侧别名写法不同属**机制差异**（原型直接别名；前端由 Tailwind v4 `@theme` 生成 `hsl(var(--x))`），不是漂移；
> **漂移的判据是「取值来源不唯一」**（同一语义两处各带独立取值）。
