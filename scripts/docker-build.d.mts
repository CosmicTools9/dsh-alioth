export function listSourceFiles(repoDir: string, cwdName?: string): string[];
export function stageSourceTree(sourceDir: string, destDir: string): number;
export function stageDockerBuildContext(options: {
  dshRoot: string;
  harnessRoot: string;
  metaRoot: string;
  contextDir: string;
}): { dsh: number; harness: number; meta: number };
export function parseCliArgs(argv: string[]): Record<string, unknown>;
