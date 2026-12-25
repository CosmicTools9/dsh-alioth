---
name: debug-frontend-change-not-effective
description: 共享前端组件或模块前端改动不生效的取证与修复流程：为什么刷新仍是旧行为、构建产物与覆盖链排查、flex 尺寸错配与真实 DOM 测量
---

# 共享前端改动「未生效」排查

**症状**：修改共享前端组件源码或模块前端后，用户刷新仍看到旧行为，多轮「没变化」。

## 取证（先做，禁止盲改）

1. **先确认服务端/构建产物是否已出新代码**：请求实际下发的模块/组件文件，检查改动字符串是否出现；没出现 = 装载产物滞后（构建/缓存/dist），不是布局问题。
2. **浏览器端运行时真相**（给用户执行单行 console 语句，避免大段粘贴触发 token 错误）：
   - 内联属性：`el.getAttribute('style')`
   - 生效尺寸：`el.offsetWidth` / `el.getBoundingClientRect()`
   - 计算值：`getComputedStyle(el).paddingRight / .maxWidth / .scrollbarWidth / .flexBasis`
   - 覆盖规则扫描：遍历 `document.styleSheets[i].cssRules`，找含目标选择器与属性的 `cssText`（含 `!important`）。
3. **判定**：inline 属性含改动而行为未变 → 后者的优先级/布局机制问题；inline 属性无改动 → 改动未达运行时的装载产物问题。

## 根因清单（按频率）

1. **构建产物滞后**：模块消费共享组件的构建产物（dist）而非源码 → 源码修改后 MUST 重建产物并确认产物文件含改动字符串（grep）。
2. **旧内联 CSS 覆盖源码 CSS**：css 文件改动不达运行时 → 用组件内联 style 或 `useEffect` 注入 `<style id=…>`；改共享样式必须验证完整消费链（入口导入 → 样式入口）。
3. **flex 宽度错配**：容器 `flex: 0 1 Npx` / `max-width: Npx` 与内层 `minWidth: Mpx`（M > N）不一致 → 子层向右溢出 (M−N)px 被 `overflow: hidden` 裁掉 → 表现「右 padding/边距消失、左右不对称」（实测 pad=20 但 left=1 right=−21）。修复：让 `width` / `flexBasis` / `maxWidth` 与内层 minWidth 对齐（flex-basis 优先于 width，需显式覆盖）。
4. **滚动条占右 padding**：经典滚动条约 15px 叠在内容右缘；隐藏需 `scrollbar-width: none` + `::-webkit-scrollbar { width: 0 }`（webkit 需 CSS 或注入，inline 不可）。

## 收敛纪律

1. 每个「未生效」轮次先取证再改：确认服务端下发内容 + 取运行时数值（左右边距用 `getBoundingClientRect` 差值，如 `body.left - drawer.left`、`drawer.right - body.right`）。
2. 按根因修复后 MUST 重建产物再让用户硬刷新验证。
3. 用户多轮「没变化」= 强信号：先查装载产物/覆盖链，不要继续做布局微调。

## 关键数值示例

`padL=20px padR=20px`（CSS 对称）但 `L=1 R=-21` → body 比容器宽约 20px 且右溢出被裁 = drawer `flex/max-width: 300` 与内层 `minWidth: 320` 错配。修复后 `width/flexBasis/maxWidth = 320` → `L≈1 R≈1`。
