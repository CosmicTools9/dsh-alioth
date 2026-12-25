---
name: alioth-mobile
description: Android/iOS 原生屏幕设计与原生实现交接——NativeDeviceFrame 多屏设计稿、Kotlin/Compose 或 SwiftUI 原生实现、真机或模拟器证据；原生目标不得沿用 Web 壳
---

# Android/iOS 原生屏幕设计与实现

> 本技能是**指导而非清单**。产物正确的唯一判据是门禁通过 + 实际设备/模拟器验证。

## 适用边界

| 场景 | 本技能 | 为什么 |
| --- | --- | --- |
| Android/iOS 原生屏幕设计与多屏设计稿 | ✅ 核心场景 | 原生设计有独立壳、证据与实现链 |
| Kotlin/Compose、SwiftUI 实现交接与验收 | ✅ | 原生实现不是 React/Web 壳 |
| 原生 App 的 Service/ID/授权语义 | ✅（复用，不分叉） | 三端共享同一 App Service |
| Gateway/OpenActivity/Dubhe Web App/Module/Block | ❌ 归 Web 设计/模块/块技能 | Web 壳与宿主规则不同 |
| 以 WebView/Flutter/React Native 充当对等实现 | ❌ 禁止 | 原生技术红线 |

## 入口与目标解析（MUST）

- 原生路径 = `Pre-Proc/{ns}/Apps/{app}/{android|ios}/screens/**`，或同一 App 显式声明 `--platform android|ios`；混合 App 保留 Web 宿主身份，但原生目标 **MUST NOT** 继承 Web 壳、command 变体、侧栏/ModuleTabs 或 Web 导航。
- `native-screen + web`、`module/block + native`、未知 Profile、缺失 evidence Profile、显式声明冲突 ⇒ **fail-loud**；MUST NOT 静默改用 Gateway 壳。
- 同一目标必须消费统一路由输出，MUST NOT 自建宿主/平台映射。

## 设计质量门（宿主不豁免）

1. **三方向硬门**：出三份真实、结构互异的方向（原生可用设备框多屏稿或原生参考稿；形式可原生适配，但三方向不可省），停轮等用户选；选定后写 `direction-approved.md`。指定风格/平台、「iOS 不适合出三版」、「不想等」均不豁免。
2. **概念否决**：方向选定前做概念/立意评审；一票否决项未决 MUST NOT 进入实现。
3. **98 分线**：设计产物按视觉验证与渲染检查验收；原生设计稿与 Web 原型同判。
4. **事实与资产**：具名品牌先核实；logo 取不到就停下要或标注占位；反 slop（无模板感、无未核实虚构品牌）。
5. **交付自检**：类型检查 → 渲染检查（逐屏） → 视觉验证 → 宿主面检查 → 包消费检查。

## 原生设计产物（设计参考，不是生产实现）

- 源：`Pre-Proc/{ns}/Prototypes/Apps/{app}/llm-tsx/app.tsx`（或既有原生设计源），每屏一个 `NativeDeviceFrame`：`platform`、`screenId`、`title` 必填；业务内容经 children 进入安全区，设备框不承载业务/导航。
- 构建：`bun scripts/prototype-tool.js build <tsx> --platform android|ios`——产物仍为 App 原型命名 `a-v{N}.html`，自动写 `<!-- design-target: {...} -->` 元数据；MUST NOT 手改 HTML/bundle。
- 多屏：`bun scripts/prototype-tool.js render-shell app <id> --platform android|ios --screen home:首页 --screen order:订单` 可生成骨架；每屏带 `data-native-screen`，渲染检查逐屏断言（MUST 全屏有尺寸/文本，禁止只测首屏）。
- 设计报告：`a-v{N}-report.json`，`evidence_kind=design`，宿主/平台/目标指纹与当前目标一致；宿主/壳/声明变化后旧报告失效。

## 实现交接（生产 MUST 原生）

### Android

- Kotlin + Jetpack Compose（或项目既定纯 Kotlin 原生栈）；导航/主题/图标/暗色使用平台原生机制。
- 交付：可安装 APK（debug 或签名 release）、`adb install -r`、`adb shell am start`。
- 证据：`adb devices -l`、设备型号/OS、`adb exec-out screencap -p > <path>.png`、关键业务状态截图/日志；签名/安装失败即 Not verified。

### iOS

- SwiftUI（或项目既定 Swift 原生栈）；导航/主题/图标/暗色使用平台原生机制，不引入 React ThemeProvider。
- 交付：Xcode project/workspace + scheme；`xcodebuild` 构建，Simulator 或真机安装启动。
- 证据：`xcrun simctl install booted <app>`、`xcrun simctl launch booted <bundle-id>`、`xcrun simctl io booted screenshot <path>.png`；真机需签名/设备证据；编译成功不等于验收通过。

### 共同契约

- **禁止** WebView、Flutter、React Native、其他跨平台 UI 框架充当对等原生实现；HTML 只作设计参考，生产前端 MUST NOT 导入 `NativeDeviceFrame` 或任何 Web 壳适配器。
- **Token**：平台中立设计原则 + 各平台原生 theme/typography/icon 实现；MUST NOT 复制 CSS/Tailwind/React 壳机制、`lucide-react`、TopBar/Sidebar Web 尺寸或第二 Token 前缀。
- **Service/ID**：三端复用同一 App Service API、错误信封、ID string 与授权语义；MUST NOT 为原生 fork Service/数据库/状态机/端点语义。wire 上 id/fk/qk/sk/ref 一律 string；Kotlin/Swift 仅客户端内部类型可不同；大整数双向编解码无数值化/精度损失。

## 证据规则（机器可读）

- 实现证据路径 MUST 含 `implementation`（例：`Pre-Proc/{ns}/Prototypes/Apps/{app}/a-v{N}-implementation-report.json` 或 `.../implementation/`），记录 `evidence_kind=implementation`、平台、设备/会话、`targetFingerprint`；MUST NOT 覆盖设计主报告。
- 原生运行证据 = 设备/模拟器截图 + 安装/启动/签名/会话 + 关键业务状态；仅有设计稿截图、浏览器截图或编译成功 ⇒ 对应验收项 `Not verified`，MUST NOT 宣称原生 App 完整验收通过。
- 浏览器截图只可作为明确标注的附录：`web proxy — layout approximation, not native evidence`；**never PASS**。

## 禁止项

- ❌ 跳过三方向/概念否决/98 分线（含以「原生不适合」「时间紧」为由）。
- ❌ 从既有代码实现倒推单一方向并以「代码已这样」代替三方向。
- ❌ 以 WebView/Flutter/React Native 充当原生实现或给其原生验收通过。
- ❌ 浏览器截图冒充设备/模拟器证据；编译成功或 IDE Preview（Xcode Preview / Android Studio Preview）冒充设备/模拟器运行验收。
- ❌ 原生目标继承 Gateway/OpenActivity/Dubhe Web 壳、command 侧栏或 ModuleTabs。
- ❌ 为原生端新建数值型 ID wire 或分叉 Service/DB/授权语义。
- ❌ 生产前端导入设计适配器（`NativeDeviceFrame` / Web 壳适配器）。
