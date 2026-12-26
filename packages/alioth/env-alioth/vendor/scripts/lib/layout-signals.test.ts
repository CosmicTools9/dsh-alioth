/// <reference types="bun" />
import { describe, expect, test } from 'bun:test';
import {
  DESKTOP_VIEWPORT,
  dimensionsFrom,
  effectiveScore,
  isBaselined,
  LAYOUT_PROBE,
  maxSignals,
  minDimensionScore,
  narrowViolations,
  parseBaseline,
  scoreFrom,
  SCORING_VERSION,
  VISUAL_PASS_SCORE,
  type ViewportMetrics,
} from './layout-signals';

/** 夹具：三页 × 三档的**实测**信号（2026-09-19 标定，SVG 内部已排除） */
function page(vstack: [number, number, number], overlap: [number, number, number]): ViewportMetrics[] {
  const names = ['desktop', 'tablet', 'mobile'];
  const sizes: [number, number][] = [
    [1440, 900],
    [768, 1024],
    [375, 812],
  ];
  return names.map((viewport, i) => ({
    viewport,
    width: sizes[i][0],
    height: sizes[i][1],
    ready: true,
    signals: { vw: sizes[i][0], vstack: vstack[i], realOverlap: overlap[i], hOverflow: 0, clipped: 0 },
  }));
}

const ISSUES = page([0, 8, 10], [0, 0, 3]);
const TRANSPORT_WZ = page([3, 12, 12], [0, 12, 12]);
const GIT_REPO = page([0, 0, 0], [0, 0, 0]);

describe('narrowViolations（窄档劣化判据）', () => {
  test('干净页（阴性对照）零违规', () => {
    expect(narrowViolations(GIT_REPO)).toEqual([]);
  });

  test('issues：tablet 由竖排命中、mobile 由竖排+重叠命中', () => {
    const v = narrowViolations(ISSUES);
    expect(v.map((x) => x.viewport)).toEqual(['tablet', 'mobile']);
    expect(v[0].signals).toEqual(['vstack']);
    expect(v[1].signals).toEqual(['vstack', 'overlap']);
    expect(v[1].vstackDelta).toBe(10);
    expect(v[1].overlapDelta).toBe(3);
  });

  test('transport-wz：两窄档双信号命中（桌面档本身的 3 例竖排不构成违规）', () => {
    const v = narrowViolations(TRANSPORT_WZ);
    expect(v.map((x) => x.viewport)).toEqual(['tablet', 'mobile']);
    for (const item of v) expect(item.signals).toEqual(['vstack', 'overlap']);
    expect(v[0].vstackDelta).toBe(9);
  });

  test('桌面档自身的高计数不算违规（取 Δ 而非绝对值的语义）', () => {
    const desktopNoisy = page([9, 9, 9], [5, 5, 5]);
    expect(narrowViolations(desktopNoisy)).toEqual([]);
  });

  test('阈值边界：Δvstack=2 不违规、=3 违规；Δoverlap=0 不违规、=1 违规', () => {
    expect(narrowViolations(page([0, 2, 0], [0, 0, 0]))).toEqual([]);
    expect(narrowViolations(page([0, 3, 0], [0, 0, 0])).map((v) => v.viewport)).toEqual(['tablet']);
    expect(narrowViolations(page([0, 0, 0], [0, 1, 0])).map((v) => v.viewport)).toEqual(['tablet']);
  });

  test('无 desktop 基准时不下结论（信息不足）', () => {
    const noDesktop = [page([0, 1, 2], [0, 1, 2])[1]];
    expect(narrowViolations(noDesktop)).toEqual([]);
  });

  test('未就绪的档不参与判据', () => {
    const m = page([0, 9, 9], [0, 9, 9]);
    m[1].ready = false;
    m[2].ready = false;
    expect(narrowViolations(m)).toEqual([]);
  });
});

describe('scoreFrom（模型 v2：100 制，绝对信号进总分）', () => {
  test('零硬错误零违规零绝对信号 = 满分 100（98 线可达）', () => {
    expect(scoreFrom({ hardErrors: 0, violations: 0 })).toBe(100);
    expect(scoreFrom({ hardErrors: 0, violations: 0, signals: maxSignals(GIT_REPO) })).toBe(100);
  });

  test('98 线边界：2 例竖排 = 98 通过，3 例 = 97 不通过', () => {
    expect(scoreFrom({ hardErrors: 0, violations: 0, signals: { vstack: 2, realOverlap: 0, clipped: 0, hOverflow: 0 } })).toBe(98);
    expect(scoreFrom({ hardErrors: 0, violations: 0, signals: { vstack: 3, realOverlap: 0, clipped: 0, hOverflow: 0 } })).toBe(97);
  });

  test('窄屏劣化每档扣 3（封顶 4 档）；硬错误每项扣 5（封顶 6 项）；下限 60', () => {
    expect(scoreFrom({ hardErrors: 0, violations: 1 })).toBe(97);
    expect(scoreFrom({ hardErrors: 0, violations: 4 })).toBe(88);
    expect(scoreFrom({ hardErrors: 0, violations: 9 })).toBe(88);
    expect(scoreFrom({ hardErrors: 1, violations: 0 })).toBe(95);
    expect(scoreFrom({ hardErrors: 99, violations: 99 })).toBe(60);
  });

  test('绝对信号：overlap 与 h_overflow 各 2 分/例、clipped 1 分/例，均封顶 6 例', () => {
    expect(scoreFrom({ hardErrors: 0, violations: 0, signals: { vstack: 0, realOverlap: 1, clipped: 0, hOverflow: 0 } })).toBe(98);
    expect(scoreFrom({ hardErrors: 0, violations: 0, signals: { vstack: 0, realOverlap: 0, clipped: 0, hOverflow: 1 } })).toBe(98);
    expect(scoreFrom({ hardErrors: 0, violations: 0, signals: { vstack: 0, realOverlap: 0, clipped: 1, hOverflow: 0 } })).toBe(99);
    expect(scoreFrom({ hardErrors: 0, violations: 0, signals: { vstack: 0, realOverlap: 9, clipped: 9, hOverflow: 9 } })).toBe(70);
  });

  test('实测三页：干净页 100，两页实测劣化页低于 98 线', () => {
    const issues = scoreFrom({
      hardErrors: 0,
      violations: narrowViolations(ISSUES).length,
      signals: maxSignals(ISSUES),
    });
    const transport = scoreFrom({
      hardErrors: 0,
      violations: narrowViolations(TRANSPORT_WZ).length,
      signals: maxSignals(TRANSPORT_WZ),
    });
    expect(issues).toBe(82);
    expect(transport).toBe(76);
    const clean = scoreFrom({ hardErrors: 0, violations: 0, signals: maxSignals(GIT_REPO) });
    expect(clean).toBe(100);
    expect([issues, transport].every((s) => s < VISUAL_PASS_SCORE)).toBe(true);
    expect(clean).toBeGreaterThanOrEqual(VISUAL_PASS_SCORE);
  });
});

describe('effectiveScore（跨评分模型重算，按口径分流）', () => {
  const report = (over: Record<string, unknown>) => ({
    overall_score: 90,
    evaluation_method: 'smoke-test',
    scoring_inputs: { hard_errors: 0, babel_errors: 0, narrow_violations: 0 },
    viewport_metrics: GIT_REPO,
    ...over,
  });

  test('模型一致 ⇒ 用自记分（不重算）', () => {
    const eff = effectiveScore(report({ scoring_version: SCORING_VERSION }));
    expect(eff.rederived).toBe(false);
    expect(eff.score).toBe(90);
    expect(eff.basis).toBe(`v${SCORING_VERSION}`);
  });

  test('模型落后且带测量 ⇒ 按当前模型重算（干净页 90 → 100）', () => {
    const eff = effectiveScore(report({}));
    expect(eff.rederived).toBe(true);
    expect(eff.stored).toBe(90);
    expect(eff.score).toBe(100);
    expect(eff.basis).toBe(`重算 v${SCORING_VERSION}`);
  });

  test('人工口径（manual）MUST NOT 重算：人给的 92 保持 92，不被洗成满分', () => {
    const eff = effectiveScore(report({ evaluation_method: 'manual', overall_score: 92 }));
    expect(eff.rederived).toBe(false);
    expect(eff.score).toBe(92);
    expect(eff.dimensions).toBeNull();
  });

  test('模型落后且无测量（存量旧报告）⇒ 回退自记分', () => {
    const eff = effectiveScore(report({ viewport_metrics: null }));
    expect(eff.rederived).toBe(false);
    expect(eff.score).toBe(90);
    expect(eff.basis).toBe('legacy');
  });

  test('重算消费报告内的硬错误与窄屏劣化（不留口径缺口）', () => {
    const eff = effectiveScore(
      report({
        scoring_inputs: { hard_errors: 1, babel_errors: 0, narrow_violations: 2 },
        viewport_metrics: TRANSPORT_WZ,
      }),
    );
    expect(scoreFrom({
      hardErrors: 1,
      violations: 2,
      signals: maxSignals(TRANSPORT_WZ),
    })).toBe(eff.score!);
  });
});

describe('dimensionsFrom（信号驱动，不编造）', () => {
  test('无信号的维度为 null（不再恒定 85）', () => {
    const dims = dimensionsFrom(GIT_REPO, []);
    const byName = Object.fromEntries(dims.map((d) => [d.name, d.score]));
    expect(byName.Color).toBeNull();
    expect(byName.Interactive).toBeNull();
    expect(byName.Content).toBeNull();
  });

  test('干净页三维 = 100；异常页随信号/违规数下降（与总分同源）', () => {
    const clean = Object.fromEntries(dimensionsFrom(GIT_REPO, []).map((d) => [d.name, d.score]));
    expect(clean.Responsive).toBe(100);
    expect(clean.Typography).toBe(100);
    expect(clean.Layout).toBe(100);
    const broken = Object.fromEntries(dimensionsFrom(ISSUES, narrowViolations(ISSUES)).map((d) => [d.name, d.score]));
    expect(broken.Responsive).toBe(94);
    expect(broken.Typography).toBe(94);
    expect(broken.Layout).toBe(94);
  });

  test('Typography/Layout 反映真实信号计数（有区分度）', () => {
    const clean = Object.fromEntries(dimensionsFrom(GIT_REPO, []).map((d) => [d.name, d.score]));
    const broken = Object.fromEntries(dimensionsFrom(TRANSPORT_WZ, narrowViolations(TRANSPORT_WZ)).map((d) => [d.name, d.score]));
    expect(clean.Typography).toBe(100);
    expect(broken.Typography).toBe(94);
    expect(clean.Layout).toBe(100);
    expect(broken.Layout).toBe(88);
  });

  test('全部未就绪时六维皆为 null', () => {
    const notReady = GIT_REPO.map((m) => ({ ...m, ready: false }));
    expect(dimensionsFrom(notReady, []).every((d) => d.score === null)).toBe(true);
  });

  test('minDimensionScore 跳过 null；全 null 时为 Infinity', () => {
    const dims = dimensionsFrom(ISSUES, narrowViolations(ISSUES));
    expect(minDimensionScore(dims)).toBe(94);
    expect(minDimensionScore(dimensionsFrom(GIT_REPO.map((m) => ({ ...m, ready: false })), []))).toBe(Infinity);
  });
});

describe('基线机制（存量过渡）', () => {
  const baseline = parseBaseline('# 注释\n\nPre-Proc/A/x/m-v2.html\nPre-Proc/B/y/m-v9.html#mobile\n');

  test('解析：忽略注释与空行', () => {
    expect(baseline.size).toBe(2);
    expect(baseline.has('Pre-Proc/A/x/m-v2.html')).toBe(true);
  });

  test('整体路径与精确到档的基线项均可命中', () => {
    const v = narrowViolations(ISSUES)[1];
    expect(isBaselined(baseline, 'Pre-Proc/A/x/m-v2.html', v)).toBe(true);
    expect(isBaselined(baseline, 'Pre-Proc/B/y/m-v9.html', { ...v, viewport: 'mobile' })).toBe(true);
    expect(isBaselined(baseline, 'Pre-Proc/B/y/m-v9.html', { ...v, viewport: 'tablet' })).toBe(false);
    expect(isBaselined(baseline, 'Pre-Proc/C/z/m-v1.html', v)).toBe(false);
  });
});

describe('探针表达式（结构性约束）', () => {
  test('桌面档常量与窄档集合互不重叠', () => {
    expect(['tablet', 'mobile'].includes(DESKTOP_VIEWPORT)).toBe(false);
  });

  test('重叠判定 MUST 先按裁剪祖先收敛 rect（可滚动条带屏外项不参与）', () => {
    // 判据：探针源码含裁剪收敛函数、按 overflow 判定、且重叠循环用收敛后的 rects
    // 刻意截断不计（2026-10-07）：truncate/line-clamp 属设计意图 ⇒ 不得回退为「凡 overflow:hidden 即计数」
    expect(LAYOUT_PROBE).toContain('deliberateTruncate');
    expect(LAYOUT_PROBE).toContain("cs.textOverflow === 'ellipsis' && cs.whiteSpace === 'nowrap'");
    expect(LAYOUT_PROBE).toContain('const clipRect =');
    expect(LAYOUT_PROBE).toContain("cs.overflowX !== 'visible'");
    expect(LAYOUT_PROBE).toContain('const rects = nodes.map(clipRect)');
    expect(LAYOUT_PROBE).toContain('const ra = rects[i], rb = rects[j]');
    // 反例守卫：不得回退为直接使用原始 getBoundingClientRect 参与重叠判定
    expect(LAYOUT_PROBE).not.toContain('const ra = a.getBoundingClientRect()');
  });

  test('sr-only 无障碍隐藏节点被排除（类名或 1×1 绝对定位 overflow:hidden 形态）', () => {
    expect(LAYOUT_PROBE).toContain("el.classList.contains('sr-only')");
    expect(LAYOUT_PROBE).toContain("cs.position === 'absolute' && el.clientWidth <= 1 && el.clientHeight <= 1 && cs.overflow === 'hidden'");
  });
});

describe('探针行为（最小 DOM stub 执行 LAYOUT_PROBE）', () => {
  interface TextNodeStub {
    tagName: string;
    id: string;
    className: string;
    classList: { contains: (c: string) => boolean };
    children: unknown[];
    textContent: string;
    clientWidth: number;
    clientHeight: number;
    scrollWidth: number;
    parentElement: null;
    closest: () => null;
    getBoundingClientRect: () => { left: number; top: number; right: number; bottom: number; width: number; height: number };
    __cs: Record<string, string>;
  }

  function textNode(opts: {
    text: string;
    className?: string;
    position?: string;
    width?: number;
    height?: number;
    scrollWidth?: number;
    overflow?: string;
  }): TextNodeStub {
    const width = opts.width ?? 1;
    const height = opts.height ?? 1;
    return {
      tagName: 'SPAN',
      id: '',
      className: opts.className ?? '',
      classList: { contains: (c: string) => c === (opts.className ?? '') },
      children: [] as unknown[],
      textContent: opts.text,
      clientWidth: width,
      clientHeight: height,
      scrollWidth: opts.scrollWidth ?? width,
      parentElement: null,
      closest: () => null,
      getBoundingClientRect: () => ({ left: 0, top: 0, right: width, bottom: height, width, height }),
      __cs: {
        fontSize: '14px',
        visibility: 'visible',
        display: 'inline',
        opacity: '1',
        textOverflow: 'clip',
        whiteSpace: 'nowrap',
        overflow: opts.overflow ?? 'hidden',
        overflowX: opts.overflow ?? 'hidden',
        position: opts.position ?? 'absolute',
        webkitLineClamp: 'none',
      },
    };
  }

  function runProbe(nodes: TextNodeStub[]) {
    const doc = {
      documentElement: { clientWidth: 1440, scrollWidth: 1440 },
      querySelectorAll: (sel: string) => (sel.includes('span') ? nodes : []),
      createRange: () => ({
        selectNodeContents() {},
        getClientRects: () => [{ top: 10 }],
        detach() {},
      }),
    };
    const getComputedStyle = (el: { __cs: Record<string, string> }) => el.__cs;
    const fn = new Function('document', 'getComputedStyle', 'return ' + LAYOUT_PROBE + ';');
    return fn(doc, getComputedStyle) as { clipped: number; vstack: number };
  }

  test('sr-only 文本（类名或纯几何形态）不计入 clipped/vstack', () => {
    const byClass = textNode({ text: '任务队列', className: 'sr-only', scrollWidth: 48 });
    const byGeom = textNode({ text: '任务队列', scrollWidth: 48 });
    const res = runProbe([byClass, byGeom]);
    expect(res.clipped).toBe(0);
    expect(res.vstack).toBe(0);
  });

  test('真实非 sr-only 的 overflow:hidden 文本裁切仍计入 clipped', () => {
    const real = textNode({
      text: '一段被真实裁切的普通文本内容',
      position: 'static',
      width: 120,
      height: 20,
      scrollWidth: 200,
    });
    const res = runProbe([real]);
    expect(res.clipped).toBe(1);
    expect(res.vstack).toBe(0);
  });
});
