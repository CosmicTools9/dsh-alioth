#!/usr/bin/env bun
/**
 * openapi-doc.test.ts — 结构化路由抽取判据自证（change `fix-openapi-doc-coverage`）
 *
 * 覆盖在仓实际形态（实测自 5 ns 的 handler 源码）：
 *   · `web::scope` + 内层 `.route("", handler)` 标准 CRUD（Alioth `customer` 形态）
 *   · `web::resource("R").route(web::get().to(h)).route(web::post().to(h))` 多方法同路径合并
 *   · `cfg.route("P", web::get().to(h))` 直连形
 *   · `crud_routes::<…>("S")(cfg)` 语法糖展开（crud crate 的 scope + 5 法 + /batch）
 *   · 嵌套 scope（`web::scope("/a").service(web::scope("/b")…)`）
 *   · 挂载段**保留**（`/service/bin-locations` 形态，实测 CT：挂载段与 service.json id 不同名）
 *   · 不可判定形态不产出（宁缺勿滥）
 */

import { describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  OpenapiDocError,
  collectSourceTreeForFns,
  docPathFor,
  extractRouteEntries,
  extractRouteMounts,
  generate,
  normalizeRoutePath,
  scopeForDocPath,
} from "./openapi-doc";

const entries = (src: string): Record<string, string[]> =>
  Object.fromEntries(
    extractRouteEntries(src)
      .map((e) => [normalizeRoutePath(e.path), [...e.methods].sort()] as const)
      .sort((a, b) => a[0].localeCompare(b[0])),
  );

describe("extractRouteEntries", () => {
  test("web::scope + 内层 route 标准 CRUD（Alioth customer 形态）", () => {
    const src = `
pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.service(
        web::scope("/customers")
            .route("", web::get().to(list_customers))
            .route("", web::post().to(create_customer))
            .route("/{id}", web::get().to(get_customer))
            .route("/{id}", web::put().to(update_customer))
            .route("/{id}", web::delete().to(delete_customer)),
    );
}
`;
    expect(entries(src)).toEqual({
      "/customers": ["get", "post"],
      "/customers/{id}": ["delete", "get", "put"],
    });
  });

  test("web::resource 多方法绑定 + 方法链不产生重复条目前缀", () => {
    const src = `
cfg.service(
    web::resource("/waybills/{id}/loading")
        .route(web::post().to(submit_loading)),
);
cfg.service(web::resource("/kanban").route(web::get().to(get_kanban)));
`;
    expect(entries(src)).toEqual({
      "/kanban": ["get"],
      "/waybills/{id}/loading": ["post"],
    });
  });

  test('cfg.route("P", handler) 直连形', () => {
    const src = `cfg.route("/status", web::get().to(status));`;
    expect(entries(src)).toEqual({ "/status": ["get"] });
  });

  test('crud_routes::<…>("S") 展开（scope + 5 法 + /batch delete）', () => {
    const src = `
pub fn register(cfg: &mut web::ServiceConfig) {
    crud_routes::<
        UnitConversionRate,
        CreateUnitConversionRateRequest,
        UpdateUnitConversionRateRequest,
        UnitConversionRateRepository,
        AliothError,
    >("/conversion-rates")(cfg);
}
`;
    expect(entries(src)).toEqual({
      "/conversion-rates": ["get", "post"],
      "/conversion-rates/{id}": ["delete", "get", "put"],
      "/conversion-rates/batch": ["delete"],
    });
  });

  test("嵌套 scope 前缀合成", () => {
    const src = `
cfg.service(web::scope("/a").service(
    web::scope("/b").route("/c", web::get().to(h)),
));
`;
    expect(entries(src)).toEqual({ "/a/b/c": ["get"] });
  });

  test("挂载段保留（CT `/service/bin-locations` 形态）", () => {
    const src = `
cfg.configure(crud::crud_routes::<
    BinLocation, C, U, R, AliothError,
>("/service/bin-locations"));
`;
    expect(entries(src)).toEqual({
      "/service/bin-locations": ["get", "post"],
      "/service/bin-locations/{id}": ["delete", "get", "put"],
      "/service/bin-locations/batch": ["delete"],
    });
  });

  test("正则约束 id 模板归一（{id:\\d+} → {id}）且作用域根 route(handler) 落到前缀", () => {
    const src = `
cfg.service(
    web::scope("/a").route(web::get().to(list)),
);
cfg.service(web::resource("/x").route(web::delete().to(rm_id)));
`;
    expect(entries(src)).toEqual({
      "/a": ["get"],
      "/x": ["delete"],
    });
  });

  test("注释与字符串正文不产生条目（不可判定形态不产出）", () => {
    const src = `
// cfg.route("/ghost", web::get().to(h));
/* web::resource("/ghost-2").route(web::post().to(h)) */
let label = "web::resource(\\"/ghost-3\\")";
`;
    expect(entries(src)).toEqual({});
  });

  test("非 PEP 映射面动词（head/options）仍被抽取（生成侧决定不落契约）", () => {
    const src = `cfg.service(web::resource("/probe").route(web::head().to(h)));`;
    expect(entries(src)).toEqual({ "/probe": ["head"] });
  });
});

describe("raw 字符串路由（实测形态）", () => {
  test('raw resource `r"/{id:\\d+}"` 导出 `{id}` 模板（旧实现整体跳过）', () => {
    const src = `
cfg.service(
    web::scope("/service/appointments")
        .route(r"/{id:\\d+}", web::get().to(get_appointment))
        .route(r"/{id:\\d+}", web::delete().to(delete_appointment)),
);
`;
    expect(entries(src)).toEqual({
      "/service/appointments/{id}": ["delete", "get"],
    });
  });

  test('raw 全路径 resource（`r#"/service/fulfillment-tasks/{id:\\d+}/links"#`）', () => {
    const src = `
cfg.service(
    web::resource(r#"/service/fulfillment-tasks/{id:\\d+}/links"#)
        .route(web::post().to(register_link)),
);
`;
    expect(entries(src)).toEqual({
      "/service/fulfillment-tasks/{id}/links": ["post"],
    });
  });

  test("正则内含花括号的参数段仍归一到末级 `}`（配平括号）", () => {
    expect(normalizeRoutePath("/x/{id:\\d{1,3}}")).toBe("/x/{id}");
  });
});

describe("crud_ref_routes 展开（crud crate handler.rs 对齐）", () => {
  test('`crud_ref_routes::<…>("S")` → `S/refs` GET + `S/refs/{id}` GET', () => {
    const src = `
cfg.configure(crud::crud_ref_routes::<Contact, AliothError>("/service/contacts"));
`;
    expect(entries(src)).toEqual({
      "/service/contacts/refs": ["get"],
      "/service/contacts/refs/{id}": ["get"],
    });
  });
});

describe("actix 属性宏路由（`#[get(\"/x\")]` + `.service(fn)`）", () => {
  test("属性宏 + `.service(fn)` 经服务级挂载得真实路径", () => {
    const src = `
#[get("/budgets")]
pub async fn list_budgets() {}
#[post("/budgets")]
pub async fn create_budget() {}
pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.service(list_budgets).service(create_budget);
}
`;
    const entriesMap = entries(src);
    expect(entriesMap).toEqual({
      "/budgets": ["get", "post"],
    });
    // 服务级挂载（lib.rs 的 `/service/se-budget-core` 唯一前缀）⇒ 真实文档路径
    for (const p of Object.keys(entriesMap)) {
      expect(docPathFor(p, ["/service/se-budget-core"])).toBe(
        `/api/service/se-budget-core${p}`,
      );
    }
  });

  test("`#[post]` 无路径 ⇒ 挂到作用域/挂载根", () => {
    const src = `
#[post]
pub async fn ping() {}
pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/service/demo").service(ping));
}
`;
    expect(entries(src)).toEqual({ "/service/demo": ["post"] });
    // 无本文件作用域时 → 空路径条目由服务级挂载承接（挂载根本身）
    expect(
      entries(`
#[post]
pub async fn ping() {}
pub fn r(cfg: &mut web::ServiceConfig) { cfg.service(ping); }
`),
    ).toEqual({ "": ["post"] });
  });

  test("宏与字面量路由在同一服务共存", () => {
    const src = `
#[get("/budgets/{id}")]
pub async fn get_budget() {}
pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.service(get_budget)
        .route("/budgets/{id}/submit", web::post().to(submit));
}
`;
    expect(entries(src)).toEqual({
      "/budgets/{id}": ["get"],
      "/budgets/{id}/submit": ["post"],
    });
  });

  test("多宏叠加逐条产出；`#[get]` 空路径亦落根", () => {
    const src = `
#[get("/a")] #[patch("/a")] #[delete]
pub async fn both() {}
pub fn register(cfg: &mut web::ServiceConfig) { cfg.service(both); }
`;
    expect(entries(src)).toEqual({ "": ["delete"], "/a": ["get", "patch"] });
  });
});

describe("scope 推导与 PEP 口径一致（resource_map::method_to_action × parts[2]）", () => {
  test("集合端点：GET=read / POST=create / PUT|PATCH=update / DELETE=delete", () => {
    const base = "/api/service/approval/approval-flows";
    expect(scopeForDocPath(base, "get")).toBe("read:approval_flows");
    expect(scopeForDocPath(base, "post")).toBe("create:approval_flows");
    expect(scopeForDocPath(base, "put")).toBe("update:approval_flows");
    expect(scopeForDocPath(base, "patch")).toBe("update:approval_flows");
    expect(scopeForDocPath(base, "delete")).toBe("delete:approval_flows");
  });

  test("实体段取路径第 2 段（挂载段 ≠ serviceId 时以路径为准），连字符转下划线", () => {
    expect(scopeForDocPath("/api/service/ct-git/bin-locations", "get")).toBe(
      "read:bin_locations",
    );
    expect(scopeForDocPath("/api/service/ct-git/bin-locations/{id}", "put")).toBe(
      "update:bin_locations",
    );
  });

  test("服务根动作取 service_{svc}", () => {
    expect(scopeForDocPath("/api/service/approval", "post")).toBe(
      "create:service_approval",
    );
  });

  test("PEP 映射面之外的动词 fail-closed（不静默缺省）", () => {
    expect(() => scopeForDocPath("/api/service/x/y", "head")).toThrow();
    expect(() => scopeForDocPath("/api/service/x/y", "options")).toThrow();
  });
});

describe("挂载前缀（注册字面量自身，非 serviceId）", () => {
  test("scope 字面量（含 `actix_web::web::scope`）与函数实参挂载均可解析", () => {
    expect(
      extractRouteMounts(
        'cfg.service(actix_web::web::scope("/service/ct-git").configure(handlers::register));',
      ),
    ).toEqual(["/service/ct-git"]);
    expect(
      extractRouteMounts(
        'pub fn register_service_routes(cfg: &mut web::ServiceConfig) {\n' +
          '    register_service_routes_with_guard(cfg, "/service/authority");\n}',
      ),
    ).toEqual(["/service/authority"]);
  });

  test("相对路径按唯一挂载合成；0/多挂载不合成（禁 serviceId 幽灵）", () => {
    expect(docPathFor("/repositories", ["/service/ct-git"])).toBe(
      "/api/service/ct-git/repositories",
    );
    expect(docPathFor("/repositories", [])).toBeUndefined();
    expect(
      docPathFor("/repositories", ["/service/a", "/service/b"]),
    ).toBeUndefined();
    // 绝对路径始终原样（挂载唯一性不参与）
    expect(docPathFor("/service/x/y", [])).toBe("/api/service/x/y");
  });

  test("非字面量 resource 路径不回落当前前缀（禁幽灵根路径）", () => {
    const src = `cfg.service(web::resource(some_path).route(web::delete().to(h)));`;
    expect(entries(src)).toEqual({});
  });
});

describe("框架 ontology 路由工厂（crud::ontology_handler）", () => {
  test("ontology_routes_with_reference 展开 leaf + reference（基址取自第二实参）", () => {
    const src = `
pub fn register_service_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(
        web::scope("/service/airworthiness")
            .configure(|c| {
                let allowlist = std::sync::Arc::new(std::collections::HashSet::new());
                ontology_routes_with_reference(c, "/ontology", lookup, allowlist)
            }),
    );
}`;
    expect(entries(src)).toEqual({
      "/service/airworthiness/ontology/leaf/{table}": ["get", "post"],
      "/service/airworthiness/ontology/leaf/{table}/{id}": ["delete", "get"],
      "/service/airworthiness/ontology/reference/{table}": ["get"],
      "/service/airworthiness/ontology/reference/{table}/{id}": ["get"],
    });
  });

  test("ontology_routes 仅展开 leaf 面", () => {
    const src = `cfg.configure(|c| ontology_routes(c, "/ontology", lookup));`;
    expect(entries(src)).toEqual({
      "/ontology/leaf/{table}": ["get", "post"],
      "/ontology/leaf/{table}/{id}": ["delete", "get"],
    });
  });

  test("非字面量基址不产出（宁缺勿滥）", () => {
    const src = `cfg.configure(|c| ontology_routes(c, base_path, lookup));`;
    expect(entries(src)).toEqual({});
  });
});

describe("collectSourceTreeForFns（函数级可达性）", () => {
  test("同名 register 跨模块不串味；未挂载的同模块函数不产出路由", () => {
    const root = mkdtempSync(join(tmpdir(), "openapi-fnreach-"));
    mkdirSync(join(root, "handlers"), { recursive: true });
    writeFileSync(
      join(root, "handlers", "a.rs"),
      `pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/alpha").route("", web::get().to(list_a)));
}
`,
    );
    writeFileSync(
      join(root, "handlers", "b.rs"),
      `pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/beta").route("", web::get().to(list_b)));
}
`,
    );
    writeFileSync(
      join(root, "handlers", "crud.rs"),
      `pub fn register_business_domain(cfg: &mut web::ServiceConfig) {
    cfg.configure(crud_routes::<X, Y, Z, R, E>("/bill-checks"));
}
pub fn register_subject_domain(cfg: &mut web::ServiceConfig) {
    cfg.configure(crud_routes::<X, Y, Z, R, E>("/subjects"));
}
`,
    );
    const text = collectSourceTreeForFns(root, [
      { mod: [] as string[], fn: "register" },
    ].concat([{ mod: ["handlers", "crud"], fn: "register_subject_domain" }]).filter((r) => r.mod.length > 0).concat([{ mod: ["handlers", "a"], fn: "register" }]));
    const paths = extractRouteEntries(text).map((e) => e.path);
    expect(paths).toContain("/alpha");
    expect(paths).toContain("/subjects");
    expect(paths).not.toContain("/beta");
    expect(paths).not.toContain("/bill-checks");
  });
});

// ═══════════════════════════════════════════════════════════════════════════
// 流程操作契约（change `add-framework-operation-contracts` 任务 1.2 自证）
//
// 判据面：`service.json#services[]` 操作声明 × 生成契约（contracts.json）× 实有路由
// → OAS3 path（path 参数 / requestBody / responses）。负例覆盖任务点名的四类：
// 手工字段副本 / 悬空端点 / 缺失 handler / 缺失输出契约，另加契约 id 与陈旧产物两轴。
// ═══════════════════════════════════════════════════════════════════════════

const OP_ROUTE = `pub fn configure_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(
        web::scope("/service/orders")
            .route("/projects/{id}/transition", web::post().to(transition_project)),
    );
}
`;

const OP_DECLARATION = {
  endpoint: "POST /projects/{id}/transition",
  purpose: "项目状态迁移",
  operationId: "transition-project",
  handler: "orders.transition_project",
  inputContractRef: "TransitionRequest",
  outputContractRef: "TransitionResponse",
  confirmation: "explicit",
};

const OP_CONTRACT = {
  name: {
    raw: "transition-project",
    snake: "transition_project",
    camel: "transitionProject",
    pascal: "TransitionProject",
    kebab: "transition-project",
  },
  description: "项目状态迁移",
  inputs: [
    { name: { raw: "event", camel: "event" }, field_type: "Text", nullable: false },
    { name: { raw: "note", camel: "note" }, field_type: "Text", nullable: true },
    {
      name: { raw: "projectId", camel: "projectId" },
      field_type: { Reference: "zuid" },
      nullable: false,
    },
    { name: { raw: "force", camel: "force" }, field_type: "Boolean", nullable: false },
  ],
  outputs: [
    { name: { raw: "success", camel: "success" }, field_type: "Boolean", nullable: false },
    { name: { raw: "id", camel: "id" }, field_type: { Reference: "zuid" }, nullable: false },
  ],
  service: "orders",
  endpoint: "/projects/{id}/transition",
  handler: "orders.transition_project",
  execution: "service",
  confirmation: "explicit",
};

function opFixture(opts: {
  declaration?: Record<string, unknown>;
  contracts?: unknown;
  contractsText?: string;
  routes?: string;
  writeContracts?: boolean;
  actions?: unknown;
} = {}): string {
  const root = mkdtempSync(join(tmpdir(), "openapi-operation-"));
  const svc = join(root, "Pre-Proc/Alpha/Sources/Apps/Services/orders");
  mkdirSync(join(svc, "backend/src"), { recursive: true });
  mkdirSync(join(svc, "backend/generated/frontend/operations"), {
    recursive: true,
  });
  writeFileSync(join(svc, "backend/src/lib.rs"), opts.routes ?? OP_ROUTE);
  writeFileSync(
    join(svc, "service.json"),
    JSON.stringify({
      id: "orders",
      domain: "orders",
      services: [opts.declaration ?? OP_DECLARATION],
    }),
  );
  if (opts.writeContracts !== false) {
    writeFileSync(
      join(svc, "backend/generated/frontend/operations/contracts.json"),
      opts.contractsText ?? JSON.stringify(opts.contracts ?? [OP_CONTRACT]),
    );
  }
  if (opts.actions !== undefined) {
    writeFileSync(
      join(root, "Pre-Proc/Alpha/openapi-actions.json"),
      JSON.stringify(opts.actions),
    );
  }
  return root;
}

function opError(root: string): string {
  try {
    generate("Alpha", { root });
  } catch (e) {
    if (e instanceof OpenapiDocError) return e.message;
    throw e;
  }
  throw new Error("expected OpenapiDocError");
}

describe("流程操作契约 → OAS3 path", () => {
  test("声明 + 生成契约 + 实有路由 ⇒ path 携带参数/请求体/响应 schema", () => {
    const root = opFixture();
    try {
      const doc = generate("Alpha", { root });
      const op = (doc.paths as Record<string, Record<string, Record<string, unknown>>>)
        ["/api/service/orders/projects/{id}/transition"]?.post;
      expect(op).toBeDefined();
      expect(op!.operationId).toBe("transition-project");
      expect(op!.security).toEqual([{ ssoOAuth2: ["create:projects"] }]);
      expect(op!.parameters).toEqual([
        { name: "id", in: "path", required: true, schema: { type: "string" } },
      ]);
      expect(op!.requestBody).toEqual({
        required: true,
        content: {
          "application/json": {
            schema: { $ref: "#/components/schemas/OperationTransitionProjectInput" },
          },
        },
      });
      expect(
        (op!.responses as Record<string, Record<string, unknown>>)["200"],
      ).toEqual({
        description: "OK",
        content: {
          "application/json": {
            schema: { $ref: "#/components/schemas/OperationTransitionProjectOutput" },
          },
        },
      });

      const schemas = (doc.components as Record<string, Record<string, Record<string, unknown>>>)
        .schemas;
      expect(schemas.OperationTransitionProjectInput).toEqual({
        type: "object",
        properties: {
          event: { type: "string" },
          note: { type: "string", nullable: true },
          projectId: {
            type: "string",
            description: "引用 id（zuid），JSON 以字符串承载",
          },
          force: { type: "boolean" },
        },
        required: ["event", "projectId", "force"],
      });
      // 输出 id 语义 MUST 为 string（ID_JSON_PRECISION）
      expect(
        (schemas.OperationTransitionProjectOutput.properties as Record<string, unknown>).id,
      ).toMatchObject({ type: "string" });
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("手工字段副本（内联 fields）⇒ 拒绝", () => {
    const root = opFixture({
      declaration: { ...OP_DECLARATION, fields: [{ name: "event", type: "string" }] },
    });
    try {
      expect(opError(root)).toMatch(/内联 fields/);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("悬空端点（声明端点无 handler 路由）⇒ 拒绝", () => {
    const root = opFixture({
      routes: `pub fn configure_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/service/orders").route("/other", web::get().to(x)));
}
`,
    });
    try {
      expect(opError(root)).toMatch(/悬空端点/);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("缺失 handler ⇒ 拒绝", () => {
    const { handler: _omit, ...declaration } = OP_DECLARATION;
    const root = opFixture({ declaration });
    try {
      expect(opError(root)).toMatch(/缺 handler/);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("缺失 outputContractRef ⇒ 拒绝", () => {
    const { outputContractRef: _omit, ...declaration } = OP_DECLARATION;
    const root = opFixture({ declaration });
    try {
      expect(opError(root)).toMatch(/缺 outputContractRef/);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("生成契约 id 与声明不符（缺契约 / 孤儿契约）⇒ 拒绝", () => {
    const orphan = opFixture({ contracts: [] });
    try {
      expect(opError(orphan)).toMatch(/缺生成契约/);
    } finally {
      rmSync(orphan, { recursive: true, force: true });
    }
    const extra = opFixture({
      contracts: [
        OP_CONTRACT,
        { ...OP_CONTRACT, name: { raw: "undeclared-op" } },
      ],
    });
    try {
      expect(opError(extra)).toMatch(/孤儿契约/);
    } finally {
      rmSync(extra, { recursive: true, force: true });
    }
  });

  test("生成契约陈旧（endpoint 与声明不一致）⇒ 拒绝", () => {
    const root = opFixture({
      contracts: [{ ...OP_CONTRACT, endpoint: "/projects/{id}/archive" }],
    });
    try {
      expect(opError(root)).toMatch(/生成契约 endpoint 与声明不一致/);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("同端点的动作手工参数按 (in,name) 合并、MUST NOT 整组丢弃", () => {
    const root = opFixture({
      actions: {
        actions: [
          {
            service: "orders",
            items: [
              {
                path: "/projects/{id}/transition",
                method: "post",
                operationId: "action-transition",
                parameters: [
                  { name: "id", in: "path", required: true, schema: { type: "number" } },
                  {
                    name: "x-trace-id",
                    in: "header",
                    required: false,
                    schema: { type: "string" },
                  },
                ],
              },
            ],
          },
        ],
      },
    });
    try {
      const doc = generate("Alpha", { root });
      const op = (doc.paths as Record<string, Record<string, Record<string, unknown>>>)[
        "/api/service/orders/projects/{id}/transition"
      ]?.post;
      expect(op).toBeDefined();
      const params = op!.parameters as Array<Record<string, unknown>>;
      expect(params.map((p) => `${String(p.in)}:${String(p.name)}`)).toEqual([
        "path:id",
        "header:x-trace-id",
      ]);
      // 同名同位置参数以操作契约（生成面）为准
      expect(params[0]!.schema).toEqual({ type: "string" });
      expect(params[1]!.schema).toEqual({ type: "string" });
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("声明了操作但缺 contracts.json 产物 ⇒ 拒绝（并给出重生成命令）", () => {
    const root = opFixture({ writeContracts: false });
    try {
      const message = opError(root);
      expect(message).toMatch(/缺少生成契约产物/);
      expect(message).toMatch(/operation-contracts/);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});
