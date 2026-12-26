import { describe, expect, test } from "bun:test";
import { egoSafePreamble } from "./ego-safe-preamble";

const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;

async function loadSafeOpenTab(
  openOrReuseTab: (...args: unknown[]) => unknown,
) {
  const factory = new AsyncFunction(
    "openOrReuseTab",
    `${egoSafePreamble()}\nreturn safeOpenTab;`,
  );
  return factory(openOrReuseTab) as Promise<
    (
      url: string,
      options?: Record<string, unknown>,
      timeout?: number,
    ) => Promise<unknown>
  >;
}

describe("safeOpenTab", () => {
  test("tab helper 永不返回时有界失败，不把 warmup 卡在导航前", async () => {
    const safeOpenTab = await loadSafeOpenTab(() => new Promise(() => {}));
    const started = performance.now();

    await expect(
      safeOpenTab("about:blank", { wait: true, timeout: 15 }, 20),
    ).rejects.toThrow("openOrReuseTab watchdog timeout");
    expect(performance.now() - started).toBeLessThan(250);
  });

  test("成功时透传 URL 与选项并返回真实 tab", async () => {
    const calls: unknown[] = [];
    const tab = { id: "tab-1" };
    const safeOpenTab = await loadSafeOpenTab((...args) => {
      calls.push(args);
      return Promise.resolve(tab);
    });

    await expect(
      safeOpenTab("about:blank", { wait: true, timeout: 15 }, 20),
    ).resolves.toBe(tab);
    expect(calls).toEqual([["about:blank", { wait: true, timeout: 15 }]]);
  });
});
