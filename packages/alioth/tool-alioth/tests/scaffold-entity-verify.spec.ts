import { describe, expect, it } from "vitest";
import {
  normalizeIsahlTableCode,
  verifyScaffoldEntityTables,
  type ScaffoldOpenHandle,
} from "../src/scaffold-entity-verify.ts";

function mockHandleFactory(existingIsahlTables: readonly string[]) {
  const existing = new Set(existingIsahlTables);
  const calls: { sql: string; params: unknown[] }[] = [];
  let openCount = 0;
  let closeCount = 0;
  const openHandle: ScaffoldOpenHandle = async () => {
    openCount += 1;
    return {
      query: async (sql: string, params: unknown[] = []) => {
        calls.push({ sql, params });
        const schemas = new Set(params as string[]);
        const rows = schemas.has("isahl")
          ? [...existing].map((table_name) => ({
              table_schema: "isahl",
              table_name,
            }))
          : [];
        return { rows };
      },
      close: async () => {
        closeCount += 1;
      },
    } as never;
  };
  return {
    openHandle,
    calls,
    stats: () => ({ openCount, closeCount }),
  };
}

describe("verifyScaffoldEntityTables", () => {
  it("normalizes bare, isahl-prefixed and quoted table names and passes", async () => {
    const mock = mockHandleFactory([
      "zc_id_agre-pricing",
      "zc_id_agreement",
      "zc_id_object",
    ]);
    await verifyScaffoldEntityTables(
      "postgres://ref",
      [
        {
          serviceId: "svc-a",
          entityName: "A",
          table: 'isahl."zc_id_agre-pricing"',
          inherits: "zc_id_agreement",
        },
        {
          serviceId: "svc-a",
          entityName: "B",
          table: '"isahl"."zc_id_object"',
          inherits: '"zc_id_agre-pricing"',
        },
      ],
      mock.openHandle,
    );
    expect(mock.calls).toHaveLength(1);
    expect(mock.calls[0]?.sql).toContain("WHERE table_schema IN ($1)");
    expect(mock.calls[0]?.params).toEqual(["isahl"]);
    expect(mock.stats()).toEqual({ openCount: 1, closeCount: 1 });
  });

  it("rejects fabricated table or inherits missing from reference DB and closes handle", async () => {
    const mock = mockHandleFactory(["zc_id_agre-pricing"]);
    await expect(
      verifyScaffoldEntityTables(
        "postgres://ref",
        [
          {
            serviceId: "svc-a",
            entityName: "A",
            table: "isahl.zc_id_agre-pricing",
            inherits: "isahl.zc_id",
          },
        ],
        mock.openHandle,
      ),
    ).rejects.toThrow(/在参考库中不存在.*inherits="isahl\.zc_id"/);
    expect(mock.stats().closeCount).toBe(1);
  });

  it("rejects malformed identifiers before opening any DB connection", async () => {
    const mock = mockHandleFactory([]);
    for (const bad of [
      { table: "", inherits: "zc_id_object" },
      { table: "isahl.", inherits: "zc_id_object" },
      { table: "bad/schema.table", inherits: "zc_id_object" },
      { table: "isahl.zc_id_x", inherits: "bad/schema" },
    ]) {
      await expect(
        verifyScaffoldEntityTables(
          "postgres://ref",
          [
            {
              serviceId: "s",
              entityName: "E",
              table: bad.table,
              inherits: bad.inherits,
            },
          ],
          mock.openHandle,
        ),
      ).rejects.toThrow(/表名格式非法/);
    }
    expect(mock.stats().openCount).toBe(0);
  });

  it("treats empty/null/undefined inherits as no-parent while still checking table", async () => {
    const mock = mockHandleFactory(["zc_id_agre-pricing"]);
    await verifyScaffoldEntityTables(
      "postgres://ref",
      [
        {
          serviceId: "s",
          entityName: "E1",
          table: "isahl.zc_id_agre-pricing",
          inherits: "",
        },
        {
          serviceId: "s",
          entityName: "E2",
          table: "isahl.zc_id_agre-pricing",
          inherits: null,
        },
        {
          serviceId: "s",
          entityName: "E3",
          table: "isahl.zc_id_agre-pricing",
          inherits: undefined,
        },
        {
          serviceId: "s",
          entityName: "E4",
          table: "isahl.zc_id_agre-pricing",
          inherits: "  ",
        },
      ],
      mock.openHandle,
    );
    expect(mock.stats()).toEqual({ openCount: 1, closeCount: 1 });

    await expect(
      verifyScaffoldEntityTables(
        "postgres://ref",
        [
          {
            serviceId: "s",
            entityName: "E5",
            table: "isahl.zc_id_missing_table",
            inherits: "",
          },
        ],
        mock.openHandle,
      ),
    ).rejects.toThrow(/不存在/);
  });

  it("resolves string-or-array inherits by bridge first_non_empty rule", async () => {
    const mock = mockHandleFactory(["zc_id_agre-pricing", "zc_id_object"]);
    // 与桥 manifest_input.rs::first_inherit 一致：只消费首个非空项，尾部候选不再要求落库。
    await verifyScaffoldEntityTables(
      "postgres://ref",
      [
        {
          serviceId: "s",
          entityName: "E1",
          table: "isahl.zc_id_agre-pricing",
          inherits: ["", "isahl.zc_id_object", "unused-alternate"],
        },
      ],
      mock.openHandle,
    );
    await expect(
      verifyScaffoldEntityTables(
        "postgres://ref",
        [
          {
            serviceId: "s",
            entityName: "E2",
            table: "isahl.zc_id_agre-pricing",
            inherits: ["isahl.zc_id_fake_parent"],
          },
        ],
        mock.openHandle,
      ),
    ).rejects.toThrow(/不存在.*isahl\.zc_id_fake_parent/);
  });

  it("short-circuits empty claims without opening a connection", async () => {
    const mock = mockHandleFactory([]);
    await verifyScaffoldEntityTables("postgres://ref", [], mock.openHandle);
    expect(mock.stats().openCount).toBe(0);
  });
});

describe("normalizeIsahlTableCode", () => {
  it("matches bridge last-dot-segment and quote stripping semantics", () => {
    expect(normalizeIsahlTableCode('isahl."zc_id_x-y"')).toBe("zc_id_x-y");
    expect(normalizeIsahlTableCode('"isahl"."zc_id_x"')).toBe("zc_id_x");
    expect(normalizeIsahlTableCode("isahl.zc_id_x")).toBe("zc_id_x");
    expect(normalizeIsahlTableCode(" zc_id_x ")).toBe("zc_id_x");
  });
});
