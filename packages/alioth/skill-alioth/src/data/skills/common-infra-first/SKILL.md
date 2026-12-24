---
name: common-infra-first
description: 通用基础设施与复用优先——前端 CRUD 与表单优先走通用 hooks/组件、引用选择一律 ReferenceSelect、id 语义一律 string；设计实体、写模块或生成字段表单前必读
---

# 通用基础设施优先（消费侧运行版）

## 四查义务

在写自定义 SQL、自定义实体查询包装、自定义表单选择器或自定义字段组件前，必须先查：① 既有 `crud` 通用面与 trait 是否已支持；② 前端共享 hooks / `form/*` 组件是否已覆盖；③ 共享工具函数是否已提供；④ 既有同类模块参考实现。确需自造时必须在设计说明里写明不可复用的具体理由。

## 后端规则

1. 常规实体 CRUD 与分页查询 MUST 走 `crud` 通用仓储/查询面，不手写一套与实体元数据脱节的平行 `SELECT` 投影列表。
2. 引用字段显示值解析使用既有 `_refs` / 引用解析机制；允许手写 SQL 的例外是聚合统计、报表、按引用属性过滤或树遍历——**普通「把 id 转成名称显示」不属于例外**。
3. `serde` 字段命名严格 camelCase；id 参数与返回值用字符串反序列化（配合平台 id serde 工具），不要自定义有损解析。

## 前端规则

1. 实体列表/详情/保存优先使用平台 crud hooks 与 `AutoForm` / `EntityFormPage` / `FormDrawer` 等通用表单件；`crud` hooks 的 id 形参一律是 `string`。
2. **引用选择 MUST 用 `ReferenceSelect`**：凡字段类型为 `m2o` / `m2n` / `hm` / 关系引用（存的是另一实体的 id），UI 控件必须使用可搜索的 `ReferenceSelect`（或其封装），**禁止用普通文本输入框让用户手填 id**，也禁止写死静态下拉项模拟动态引用。
3. **禁止客户端 `byId` 循环拼接显示名**：优先用列表接口返回的 `_refs` / 显示字段，不要拉两张大表在前端 join 后取名称。
4. **id 一律 `string`**：禁止对 id 调用 `Number()` / `parseInt` 做数值比较或算术后转回字符串；字符串与数字往返比较（如 `String(a) === String(b)` 前先确认源类型）也比 `Number(a) === Number(b)` 安全，但首选从接口到状态全程保持字符串。

## 自检

交付前 grep 自己写的改动：是否出现 `ReferenceSelect` 被 `<input>` 替代、`Number(` 处理 id 字段、手写 `byId.get(` 映射显示名——命中任一即回改。
