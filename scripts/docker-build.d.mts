export function listSourceFiles(repoDir: string, cwdName?: string): string[];
export function stageSourceTree(sourceDir: string, destDir: string): number;
export function stageEgoLite(egoLiteHome: string, destDir: string): string;
export function stageDockerBuildContext(options: {
  dshRoot: string;
  harnessRoot: string;
  metaRoot: string;
  contextDir: string;
  egoLiteHome?: string;
  withoutEgoLite?: boolean;
}): { dsh: number; harness: number; meta: number; egoLite: number };
export function parseCliArgs(argv: string[]): Record<string, unknown>;
