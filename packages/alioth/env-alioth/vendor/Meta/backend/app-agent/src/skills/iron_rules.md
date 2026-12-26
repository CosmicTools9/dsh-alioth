# 消费侧运行时铁律（单源注入块，编译期嵌入 AppAgent 技能步 prompt）

以下规则为运行时领域铁律（复用优先、`ReferenceSelect` 引用选择、`id` 为 string、Request DTO 完整字段、统一附件标准与内容区滚动），技能步骤内 MUST 遵守：

1. **复用优先与引用选择**：前端写面优先经 crud 通用面与 `@alioth/composables`；引用/外键字段选择器 MUST 用 `ReferenceSelect`（禁止自写裸 input/静态下拉模拟引用选择）；id 语义一律 `string`（禁止 number 截断雪花/长 id）。
2. **Request DTO 完整字段（`serde` 契约）**：生成 Service 的 HTTP 写接口 Request DTO 没有 `serde(default)`——调用 create/update MUST 提交完整字段集（不得省略无 default 的字段，否则 400 `missing field`）；Rust 结构体字段名/serde rename 必须与 DTO 契约逐字对齐；`field_type="reference"` 关系字段必须带完整 `reference_config`（`target_table` + 非空 `local_key`/`junction_table`）。
3. **附件管理统一标准**：凡涉及单据附件 MUST 含「附件入口按钮 + 附件列表 + 缩略图预览 + 预览/下载/删除按钮 + 删除二次确认弹窗 + 点击遮罩关闭」；删除走软删并同步清理归属单据附件引用，不得留孤儿引用。
4. **内容区滚动与壳契约**：Gateway/OpenActivity 内容区不支持整页滚动——多数据面须锁定容器高度并内部滚动（`content-scroll` 门禁会拦）；App 壳 Tab 表一律 import 派生件 `llm-tsx/generated/app-tabs`，禁止手写三表 Tabs；OA/native 壳按 Host Profile 分派，禁在 OpenActivity 写 `host: "openactivity"` 到 app.json。
