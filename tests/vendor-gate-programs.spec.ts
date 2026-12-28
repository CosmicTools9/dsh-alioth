import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import path from 'node:path'
import { describe, expect, it } from 'vitest'
import { unreachableGatePrograms } from '@dsh-alioth/skill-alioth'

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const VENDOR = path.join(REPO_ROOT, 'packages', 'alioth', 'env-alioth', 'vendor')

describe('vendored adapter gate programs', () => {
  it('resolves every gate script the vendored adapters invoke', () => {
    // A missing script spawns ENOENT, classifies as path-missing (not
    // LLM-fixable) and stalls the track permanently — the sync set must carry
    // each script and its data. Regression: check-block-json.ts and
    // audit-service-spec.ts were referenced by alioth-block 1.1 / alioth-service
    // 1.5 while absent from the vendor tree.
    expect(unreachableGatePrograms(path.join(VENDOR, 'skill-adapters'), VENDOR)).toEqual([])
  })

  it('resolves relative import closure of gate scripts (e.g. capability-catalog -> ./schema)', () => {
    // Regression: capability-catalog.ts was in SYNC_SET but its relative
    // dependency scripts/schema/ (index.ts + *.schema.json data) was not, so
    // module 1.2 failed at module load with Cannot find module './schema'.
    const seen = new Set<string>()
    const queue = [...reachableScriptFiles(path.join(VENDOR, 'skill-adapters'))]
    const missing: string[] = []
    const importRe = /(?:from|import)\s*\(?\s*['"](\.{1,2}\/[^'"]+)['"]/g
    while (queue.length > 0) {
      const file = queue.pop()!
      if (seen.has(file)) continue
      seen.add(file)
      const text = readFileSync(file, 'utf8')
      for (const match of text.matchAll(importRe)) {
        const spec = match[1]!
        const base = path.resolve(path.dirname(file), spec)
        const candidates = [base, `${base}.ts`, `${base}.mjs`, `${base}.js`, `${base}.json`, path.join(base, 'index.ts')]
        const hit = candidates.find((c) => existsSync(c) && statSync(c).isFile())
        if (!hit) {
          missing.push(`${path.relative(VENDOR, file)} -> ${spec}`)
          continue
        }
        // Non-code data imports (json/yaml) are terminal leaves; follow code files.
        if (/\.(?:ts|mjs|js)$/.test(hit) && path.resolve(hit).startsWith(VENDOR)) queue.push(hit)
      }
    }
    expect(missing).toEqual([])
  })
})

function reachableScriptFiles(adaptersDir: string): string[] {
  const files: string[] = []
  for (const name of readdirSync(adaptersDir)) {
    if (!name.endsWith('.yaml') || name.startsWith('_')) continue
    const text = readFileSync(path.join(adaptersDir, name), 'utf8')
    for (const m of text.matchAll(/-\s+['"]?((?:scripts|Meta\/backend\/app-agent\/skill-adapters\/scripts)\/[A-Za-z0-9_./-]+\.(?:ts|mjs|js|sh))['"]?/g)) {
      const p = path.resolve(VENDOR, m[1]!)
      if (/\.(?:ts|mjs|js)$/.test(p) && existsSync(p)) files.push(p)
    }
  }
  return files
}
