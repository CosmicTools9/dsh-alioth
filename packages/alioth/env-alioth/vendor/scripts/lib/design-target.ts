import { existsSync, readFileSync, readdirSync } from "node:fs";
import path from "node:path";
import { nsSourcesDir } from "./preproc-layout.mjs";
import { isRecord } from "./type-guards";

export type DesignLevel = "app" | "module" | "block" | "native-screen";
export type DesignRuntime = "web" | "android" | "ios";
export type AppWebHost = "gateway" | "openactivity" | "dubhe-agent" | "none";
export type ExecutionProfile =
  | "gateway"
  | "openactivity"
  | "dubhe-agent"
  | "dubhe-command"
  | "android"
  | "ios";

export interface DesignTargetInput {
  repoRoot: string;
  path?: string;
  requirement?: string;
  platform?: DesignRuntime;
  host?: Exclude<AppWebHost, "none">;
  /**
   * 显式声明文件（相对 repoRoot 或绝对路径）。AppAgent staging 阶段把新 app.json
   * 写在 staging 目录、正式位置仍是上一版声明；构建 MUST 消费 staged 声明而不是
   * 旧 app.json（否则宿主变更/首次 compose 会退回 gateway 缺省）。
   */
  declaration?: string;
}

export interface DesignTarget {
  level: DesignLevel;
  runtime: DesignRuntime;
  appWebHost: AppWebHost;
  executionProfile: ExecutionProfile;
}

export interface HostProfile {
  skillOwner: string;
  productionShell: string | null;
  prototypeAdapter: string;
  evidenceProfile: string;
}

export type HostProfileMap = Record<ExecutionProfile, HostProfile>;

const profileNames: readonly ExecutionProfile[] = [
  "gateway",
  "openactivity",
  "dubhe-agent",
  "dubhe-command",
  "android",
  "ios",
];
const profileFields = [
  "skillOwner",
  "productionShell",
  "prototypeAdapter",
  "evidenceProfile",
] as const;

export function loadHostProfiles(
  root = path.resolve(import.meta.dirname, "../.."),
): HostProfileMap {
  const profilePath = path.join(
    root,
    ".agents",
    "skills",
    "alioth-design",
    "references",
    "host-profiles.json",
  );
  let value: unknown;
  try {
    value = JSON.parse(readFileSync(profilePath, "utf8"));
  } catch (error) {
    throw new Error(`Host Profile 无法加载: ${profilePath}`, { cause: error });
  }
  if (!value || typeof value !== "object" || Array.isArray(value))
    throw new Error(`Host Profile 必须是对象: ${profilePath}`);
  const entries = Object.entries(value);
  for (const [name, profile] of entries) {
    if (!profileNames.includes(name as ExecutionProfile))
      throw new Error(`Host Profile 未知键 ${name}: ${profilePath}`);
    if (!profile || typeof profile !== "object" || Array.isArray(profile))
      throw new Error(`Host Profile ${name} 必须是对象: ${profilePath}`);
    for (const field of Object.keys(profile))
      if (!profileFields.includes(field as (typeof profileFields)[number]))
        throw new Error(`Host Profile 未知键 ${name}.${field}: ${profilePath}`);
    for (const field of profileFields) {
      const fieldValue = (profile as Record<string, unknown>)[field];
      if (
        (field === "productionShell" && fieldValue === null) ||
        (typeof fieldValue === "string" && fieldValue.length > 0)
      )
        continue;
      throw new Error(`Host Profile 缺失或非法 ${name}.${field}: ${profilePath}`);
    }
  }
  for (const name of profileNames)
    if (!Object.hasOwn(value, name))
      throw new Error(`Host Profile 缺失 ${name}: ${profilePath}`);
  return value as HostProfileMap;
}

function readJsonObject(file: string): Record<string, unknown> {
  let value: unknown;
  try {
    value = JSON.parse(readFileSync(file, "utf8"));
  } catch (error) {
    throw new Error(`声明文件不可解析: ${file}`, { cause: error });
  }
  if (!isRecord(value)) throw new Error(`声明文件必须是对象: ${file}`);
  return value;
}

interface AppDeclarationSnapshot {
  file: string;
  host: unknown;
  shell: unknown;
  modules: string[];
}

/** ns 下全部 App 声明快照（按路径排序，保证归属解析确定性）。 */
function appDeclarations(nsDir: string): AppDeclarationSnapshot[] {
  const appsDir = path.join(nsDir, "Apps");
  if (!existsSync(appsDir)) return [];
  const out: AppDeclarationSnapshot[] = [];
  for (const entry of readdirSync(appsDir, { withFileTypes: true })) {
    if (!entry.isDirectory() || entry.name.startsWith(".")) continue;
    const file = path.join(appsDir, entry.name, "app.json");
    if (!existsSync(file)) continue;
    const json = readJsonObject(file);
    const config = isRecord(json.config) ? json.config : {};
    const modules = Array.isArray(config.modules)
      ? config.modules.filter((value): value is string => typeof value === "string")
      : [];
    out.push({ file, host: json.host, shell: json.shell, modules });
  }
  out.sort((a, b) => a.file.localeCompare(b.file));
  return out;
}

/** ns 下模块声明的 Block 归属（`module.json#blockAssembly.blocks[].id`）。 */
function moduleBlockOwners(nsDir: string): Array<{ id: string; blocks: string[] }> {
  const modulesDir = path.join(nsSourcesDir(nsDir), "Modules");
  if (!existsSync(modulesDir)) return [];
  const out: Array<{ id: string; blocks: string[] }> = [];
  for (const entry of readdirSync(modulesDir, { withFileTypes: true })) {
    if (!entry.isDirectory() || entry.name.startsWith(".")) continue;
    const moduleJsonPath = path.join(modulesDir, entry.name, "module.json");
    if (!existsSync(moduleJsonPath)) continue;
    const json = readJsonObject(moduleJsonPath);
    const assembly = isRecord(json.blockAssembly) ? json.blockAssembly : {};
    const blocks = Array.isArray(assembly.blocks)
      ? assembly.blocks
          .map((block) =>
            isRecord(block) && typeof block.id === "string" ? block.id : null,
          )
          .filter((id): id is string => Boolean(id))
      : [];
    const id = typeof json.id === "string" ? json.id : entry.name;
    out.push({ id, blocks });
  }
  return out;
}

/** Block → 归属 Module：模块 blockAssembly 优先，回退 `block.json#sharing.ownerModule`。 */
function owningModulesOfBlock(nsDir: string, blockId: string): string[] {
  const owners = new Set<string>();
  for (const module of moduleBlockOwners(nsDir))
    if (module.blocks.includes(blockId)) owners.add(module.id);
  if (owners.size === 0) {
    const blockJsonPath = path.join(
      nsSourcesDir(nsDir),
      "Blocks",
      blockId,
      "block.json",
    );
    const blockJson = existsSync(blockJsonPath)
      ? readJsonObject(blockJsonPath)
      : null;
    const sharing = blockJson && isRecord(blockJson.sharing) ? blockJson.sharing : {};
    const owner = sharing.ownerModule;
    if (typeof owner === "string" && owner.includes("/")) {
      const moduleId = owner.slice(owner.lastIndexOf("/") + 1);
      if (moduleId) owners.add(moduleId);
    }
  }
  return [...owners].sort();
}

/**
 * Module/Block 的所属 App 声明路径。
 *
 * - 无归属 App：null（缺省 Gateway，与实际无宿主声明的模块一致）。
 * - 多个 App 且 (host, shell) 全同：取排序首份声明（确定性）。
 * - 多个 App 且宿主声明冲突：fail-loud，列出候选声明。
 */
function owningAppDeclaration(
  nsDir: string,
  kind: "module" | "block",
  id: string,
): string | null {
  const moduleIds =
    kind === "module" ? [id] : owningModulesOfBlock(nsDir, id);
  if (moduleIds.length === 0) return null;
  const candidates = appDeclarations(nsDir).filter((app) =>
    moduleIds.some((moduleId) => app.modules.includes(moduleId)),
  );
  if (candidates.length <= 1) return candidates[0]?.file ?? null;
  const hostKeys = new Set(
    candidates.map((app) => JSON.stringify([app.host ?? "gateway", app.shell ?? null])),
  );
  if (hostKeys.size > 1)
    throw new Error(
      `${kind === "module" ? "Module" : "Block"} ${id} 归属多个 App 且宿主声明冲突: ` +
        candidates
          .map(
            (app) =>
              `${app.file}(host=${String(app.host ?? "gateway")}, shell=${String(app.shell ?? "standard")})`,
          )
          .join(", "),
    );
  return candidates[0].file;
}

function declarationPath(repoRoot: string, targetPath: string): string | null {
  if (!targetPath) return null;
  if (path.basename(targetPath) === "app.json") return targetPath;

  const relative = path.relative(path.join(repoRoot, "Pre-Proc"), targetPath);
  const [ns, area, ...rest] = relative.split(path.sep);
  if (!ns || relative.startsWith("..")) return null;
  const nsDir = path.join(repoRoot, "Pre-Proc", ns);
  if (area === "Apps" && rest[0])
    return path.join(repoRoot, "Pre-Proc", ns, "Apps", rest[0], "app.json");
  if (area === "Prototypes" && rest[0] === "Apps" && rest[1])
    return path.join(repoRoot, "Pre-Proc", ns, "Apps", rest[1], "app.json");
  // Module/Block 无自己的宿主声明：沿「App#config.modules / module#blockAssembly」反查所属 App。
  if (area === "Prototypes" && rest[0] === "Modules" && rest[1])
    return owningAppDeclaration(nsDir, "module", rest[1]);
  if (area === "Prototypes" && rest[0] === "Blocks" && rest[1])
    return owningAppDeclaration(nsDir, "block", rest[1]);
  if (area === "Sources" && rest[0] === "Apps" && rest[1] === "Modules" && rest[2])
    return owningAppDeclaration(nsDir, "module", rest[2]);
  if (area === "Sources" && rest[0] === "Apps" && rest[1] === "Blocks" && rest[2])
    return owningAppDeclaration(nsDir, "block", rest[2]);
  if (area === "Sources" && rest[0] === "Modules" && rest[1])
    return owningAppDeclaration(nsDir, "module", rest[1]);
  if (area === "Sources" && rest[0] === "Blocks" && rest[1])
    return owningAppDeclaration(nsDir, "block", rest[1]);
  if (area === "Sources" && rest[0] === "Apps" && rest[1])
    return path.join(nsSourcesDir(nsDir), rest[1], "app.json");
  // OpenActivity App 声明：Pre-Proc/{ns}/Open/Apps/{app}/app.json；
  // 原型面 Prototypes/Open/Apps/{app}/... 与 Sources/Open/Apps/{app}/... 都回指该声明。
  if (area === "Open" && rest[0] === "Apps" && rest[1])
    return path.join(repoRoot, "Pre-Proc", ns, "Open", "Apps", rest[1], "app.json");
  if (area === "Prototypes" && rest[0] === "Open" && rest[1] === "Apps" && rest[2])
    return path.join(repoRoot, "Pre-Proc", ns, "Open", "Apps", rest[2], "app.json");
  if (area === "Sources" && rest[0] === "Open" && rest[1] === "Apps" && rest[2])
    return path.join(repoRoot, "Pre-Proc", ns, "Open", "Apps", rest[2], "app.json");
  return null;
}

export function resolveDesignTarget(input: DesignTargetInput): DesignTarget {
  const profiles = loadHostProfiles(input.repoRoot);
  const targetPathValue = input.path ? path.resolve(input.repoRoot, input.path) : "";
  const declarationFile = input.declaration
    ? path.resolve(input.repoRoot, input.declaration)
    : declarationPath(input.repoRoot, targetPathValue);
  if (input.declaration && (declarationFile === null || !existsSync(declarationFile)))
    throw new Error(`显式声明文件不存在: ${declarationFile}`);
  const hasDeclaration = Boolean(declarationFile && existsSync(declarationFile));
  const declaration = hasDeclaration
    ? (JSON.parse(readFileSync(declarationFile!, "utf8")) as Record<string, unknown>)
    : {};
  const declaredHost =
    declaration.host === undefined
      ? (input.host ?? "gateway")
      : declaration.host;
  if (
    input.host &&
    declaration.host !== undefined &&
    input.host !== declaration.host
  )
    throw new Error(
      `input.host=${input.host} 与 app.json#host=${String(declaration.host)} 冲突 (${declarationFile})`,
    );
  if (input.host === "openactivity")
    throw new Error(
      "input.host=openactivity 不支持：OpenActivity 仅由 Pre-Proc/{ns}/Prototypes/Open/Apps 路径派生",
    );
  if (declaredHost !== "gateway" && declaredHost !== "dubhe-agent")
    throw new Error(
      `app.json#host 未知宿主: ${String(declaredHost)}（canonical schema 仅 gateway|dubhe-agent；OA 由 Prototypes/Open/Apps 路径派生） (${declarationFile})`,
    );
  const shell = declaration.shell;
  if (shell !== undefined && shell !== "command")
    throw new Error(
      `app.json#shell 未知壳: ${String(shell)}（仅允许 command 或省略；standard = 省略） (${declarationFile})`,
    );
  if (shell === "command" && declaration.host === undefined)
    throw new Error(
      `app.json#shell=command 要求 app.json#host=dubhe-agent (${declarationFile})`,
    );
  if (shell === "command" && declaredHost !== "dubhe-agent")
    throw new Error(
      `app.json#host=${declaredHost} 与 app.json#shell=command 冲突 (${declarationFile})`,
    );
  const preProcSegments = path
    .relative(path.join(input.repoRoot, "Pre-Proc"), targetPathValue)
    .split(path.sep);
  const openPath =
    preProcSegments[1] === "Open" ||
    ((preProcSegments[1] === "Sources" || preProcSegments[1] === "Prototypes") &&
      preProcSegments[2] === "Open");
  if (openPath && input.host)
    throw new Error(
      `input.host=${input.host} 与 path Open=openactivity 冲突 (${input.path})`,
    );
  if (openPath && declaration.host !== undefined && declaration.host !== "gateway")
    throw new Error(
      `Open 路径要求 app.json 省略 host 或 host=gateway；当前 host=${String(declaration.host)} (${declarationFile})`,
    );
  const segments = targetPathValue.split(path.sep);
  const requirement = input.requirement?.toLowerCase() ?? "";
  const runtime =
    input.platform ??
    (segments.includes("android") || requirement.includes("android")
      ? "android"
      : segments.includes("ios") || requirement.includes("ios")
        ? "ios"
        : "web");
  const appWebHost =
    runtime === "web" || openPath || input.host || hasDeclaration
      ? openPath
        ? "openactivity"
        : declaredHost
      : "none";
  if (runtime === "web" && appWebHost === "none")
    throw new Error("runtime=web 要求 appWebHost != none");
  const executionProfile: ExecutionProfile =
    runtime === "web"
      ? openPath
        ? "openactivity"
        : declaredHost === "dubhe-agent" && shell === "command"
          ? "dubhe-command"
          : declaredHost
      : runtime;
  const nativeScreenPath =
    preProcSegments[1] === "Apps" &&
    (preProcSegments[3] === "android" || preProcSegments[3] === "ios") &&
    preProcSegments[4] === "screens";
  const level: DesignLevel =
    requirement.includes("native-screen") ||
    nativeScreenPath ||
    (runtime !== "web" && requirement.includes("页面"))
      ? "native-screen"
      : !input.path &&
          (requirement.includes("block") || requirement.includes("组件"))
        ? "block"
        : !input.path &&
            (requirement.includes("module") || requirement.includes("模块"))
          ? "module"
          : segments.includes("Blocks")
        ? "block"
        : segments.includes("Modules")
          ? "module"
          : "app";
  if (level === "native-screen" && runtime === "web")
    throw new Error(`native-screen + runtime=web 非法 (${input.requirement ?? input.path})`);
  if (runtime !== "web" && (level === "module" || level === "block"))
    throw new Error(`${level} + native 非法 (${input.path})`);
  if (!profiles[executionProfile].evidenceProfile)
    throw new Error(`Host Profile 缺失 evidenceProfile: ${executionProfile}`);
  return {
    level,
    runtime,
    appWebHost,
    executionProfile,
  };
}
