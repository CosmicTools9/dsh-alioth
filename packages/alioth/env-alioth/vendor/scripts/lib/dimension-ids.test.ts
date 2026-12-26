// dimension-ids 单测：同 code 多活行时取值必须确定（最小 id / bigint 语义）
import { describe, expect, it } from "bun:test";
import { minIdPerCode } from "./dimension-ids";

describe("minIdPerCode", () => {
  it("同 code 多行取最小 id（与查询返回序无关）", () => {
    const a = minIdPerCode([
      ["FJA", "23867137802976131"],
      ["FJA", "19703181490572233"],
    ]);
    const b = minIdPerCode([
      ["FJA", "19703181490572233"],
      ["FJA", "23867137802976131"],
    ]);
    expect(a.get("FJA")).toBe("19703181490572233");
    expect(b.get("FJA")).toBe("19703181490572233");
  });

  it("按 bigint 比较而非字典序（位数不同时字典序会选错）", () => {
    const map = minIdPerCode([
      ["X", "1000"],
      ["X", "999"],
    ]);
    expect(map.get("X")).toBe("999");
  });

  it(">2^53 的 17 位 id 逐位保留（不经 Number 舍入）", () => {
    const map = minIdPerCode([
      ["JE", "24214111739914401"],
      ["JE", "209980265746976968"],
    ]);
    expect(map.get("JE")).toBe("24214111739914401");
    expect(map.get("JE")).not.toBe("24214111739914400");
  });

  it("不同 code 互不干扰；空 code / 空 id 跳过", () => {
    const map = minIdPerCode([
      ["A", "5"],
      ["B", "7"],
      ["", "9"],
      ["C", ""],
    ]);
    expect([...map.entries()]).toEqual([
      ["A", "5"],
      ["B", "7"],
    ]);
  });

  it("非数字 id 只占位、不覆盖已有正常值", () => {
    const map = minIdPerCode([
      ["D", "zzz"],
      ["D", "12"],
      ["E", "3"],
      ["E", "yyy"],
    ]);
    expect(map.get("D")).toBe("12");
    expect(map.get("E")).toBe("3");
  });
});
