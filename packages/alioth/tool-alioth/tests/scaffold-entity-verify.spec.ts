import { describe, expect, it } from "vitest";
import {
  normalizeIsahlTableCode,
  verifyScaffoldEntityTables,
  type ScaffoldOpenHandle,
} from "../src/scaffold-entity-verify.ts";

function mockHandleFactory(existingTables: readonly string[]) {
  const existing = new Set(existingTables);
  const calls: { sql: string; params: unknown[] }[] = [];
  let openCount = 0;
  let closeCount = 0;
  const openHandle: ScaffoldOpenHandle = async () => {
    openCount += 1;
    return {
      query: async (sql: string, params: unknown[] = []) => {
        calls.push({ sql, params });
        const rows = (params as string[])
          .filter((code) => existing.has(code))
          .map((table_name) => ({ table_name }));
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
          table: "isahl.zc_id_object",
          inherits: '"zc_id_agre-pricing"',
        },
      ],
      mock.openHandle,
    );
    expect(mock.calls).toHaveLength(1);
    expect(mock.calls[0]?.sql).toContain(
      "WHERE table_schema = 'isahl' AND table_name IN ($1, $2, $3)",
    );
    expect(mock.calls[0]?.params).toEqual([
      "zc_id_agre-pricing",
      "zc_id_agreement",
      "zc_id_object",
    ]);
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
    ).rejects.toThrow(
      /在参考库 isahl schema 中不存在.*inherits="isahl\.zc_id"/,
    );
    expect(mock.stats().closeCount).toBe(1);
  });

  it("rejects malformed identifiers before opening any DB connection", async () => {
    const mock = mockHandleFactory([]);
    for (const bad of [
      { table: "", inherits: "zc_id_object" },
      { table: "isahl.", inherits: "zc_id_object" },
      { table: "foo.bar", inherits: "zc_id_object" },
      { table: "isahl.zc_id_x", inherits: "foo.bar" },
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

  it("short-circuits empty claims without opening a connection", async () => {
    const mock = mockHandleFactory([]);
    await verifyScaffoldEntityTables("postgres://ref", [], mock.openHandle);
    expect(mock.stats().openCount).toBe(0);
  });
});

describe("normalizeIsahlTableCode", () => {
  it("strips optional isahl. prefix and double quotes", () => {
    expect(normalizeIsahlTableCode('isahl."zc_id_x-y"')).toBe("zc_id_x-y");
    expect(normalizeIsahlTableCode('"isahl.zc_id_x"')).toBe("zc_id_x");
    expect(normalizeIsahlTableCode(" zc_id_x ")).toBe("zc_id_x");
  });
});
