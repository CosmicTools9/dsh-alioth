---
name: alioth-service-request-dto-payload
description: 写/改 AliothStudio Service HTTP 写接口（前端 api 层、脚本、集成客户端）前必读：Request DTO 无 serde default，必须提交完整字段集否则 400 missing field
---

# Request DTO 完整字段契约

## 硬事实

- 生成的 `Create*Request` / `Update*Request` 带 camelCase serde 重命名且**没有 `serde(default)`**。请求体缺任一非默认字段时，后端直接返回 HTTP 400（形如 `Json deserialize error: missing field ...`），业务校验根本还没执行。
- 模板**只对数组明细字段**（如聚合 `items`）加 default：`Create` 的明细可省略，`Update` 的 `items` 省略或为 `null` 表示保留原明细。其余字段一律按 Request 结构体显式给出。
- 字段 wire 类型：**所有 id 语义字段**（`id`、`*Id`、`*_ref`、`*Ref`、`fk_*` 等）在 JSON wire 上一律是**字符串**（防 JS 大整数精度丢失）；可选 id 空值用 `null`，不要传空字符串（`serde` 解析 id 会失败）。数量、金额、日期等非 id 标量按其字段类型传值。

## 做法（前端 api 层）

1. 权威字段清单 = 该 Service `models` 对应的 Request 结构体字段（转 camelCase）；也可先用只读接口拉一条真实记录核对键名。
2. 在**唯一 API 出口**集中写转换函数 `toXxxRequest(payload)`，为每个必需字段显式赋值并 `?? null` 兜底——`undefined` 会被 JSON 序列化直接丢弃，等价于漏传字段。
3. 区分 `null` 语义：后端更新若采用 COALESCE 语义，`null`（对应 None）通常表示保留原值；但 create 时 `null` 会落库为空值，非空列不要传 `null`。
4. 用 TypeScript 类型把「键全部必填（值可空）」固化到入参类型，借助 `tsc --noEmit` 在编译期拦截残缺字面量。
5. 提交前核对顶层嵌套对象（如主从表 payload）同样按目标子结构体的完整字段集展开，而不是只展开主表字段。

## 反模式（禁止）

- 手改生成的 Rust Request 结构体去加 `serde(default)`：生成产物重跑即被覆盖。
- 前端 `{ ...表单里有的几个字段 }` 直接作为 body POST：未触碰字段被省略，必报 400。
- 把长 id 当 `Number(...)` 运算后提交：精度丢失且违反字符串 id 契约。
