/**
 * Gate: vendored model artifacts stay attributable.
 *
 * packages/alioth/env-alioth/vendor/ redistributes Apache-2.0 artifacts of the
 * Alioth model (the isahl_meta structure baseline, skill-adapters, prototype
 * build chain, framework crates). This gate enforces the compliance rule from
 * AGENTS.md: LICENSE and NOTICE are present in the vendor tree and state the
 * license ("snapshot caches keep upstream license files").
 *
 * A per-file sha256 manifest (PROVENANCE.json) used to live here. It was retired
 * on 2026-09-24: the registry rows and other derived data are never committed, so
 * the manifest kept recording files a fresh clone cannot have, and every vendor
 * refresh had to hand-edit a derived file. Freshness against the truth source
 * (the AliothMeta checkout) is `pnpm run sync:framework --check`; the model registry's
 * freshness own gate is `pnpm run check:dicts`. Exit 1 on violation.
 */
import { existsSync, statSync } from 'node:fs'
import { readdir, readFile } from 'node:fs/promises'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  checkKnowledgePack,
  checkKnowledgePackSourceDrift,
} from './check-knowledge-pack.ts'

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url))
const REPO_ROOT = path.resolve(SCRIPT_DIR, '..')
const VENDOR_DIR = path.join(REPO_ROOT, 'packages', 'alioth', 'env-alioth', 'vendor')
const META_ROOT = path.resolve(process.env.ALIOTH_META_ROOT ?? path.join(REPO_ROOT, '..', 'AliothMeta'))

async function walk(dir: string): Promise<string[]> {
  const out: string[] = []
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) out.push(...await walk(full))
    else if (entry.isFile()) out.push(full)
  }
  return out
}

async function main(): Promise<void> {
  if (process.argv.includes('--update')) {
    console.error('vendor gate: --update was retired with PROVENANCE.json (2026-09-24); nothing to record')
    process.exitCode = 1
    return
  }

  const diskFiles = (await walk(VENDOR_DIR))
    .map(f => path.relative(VENDOR_DIR, f))
    .sort()

  const problems: string[] = []

  // 1. compliance files present
  for (const required of ['LICENSE', 'NOTICE']) {
    if (!diskFiles.includes(required)) {
      problems.push(`missing compliance file: vendor/${required}`)
    }
  }
  const notice = await readFile(path.join(VENDOR_DIR, 'NOTICE'), 'utf8').catch(() => '')
  if (!notice.includes('Apache License, Version 2.0')) {
    problems.push('vendor/NOTICE does not state the Apache-2.0 license')
  }
  const license = await readFile(path.join(VENDOR_DIR, 'LICENSE'), 'utf8').catch(() => '')
  if (!license.includes('Apache License')) {
    problems.push('vendor/LICENSE does not look like the Apache-2.0 text')
  }

  // Consumer knowledge-pack integrity, hygiene and MANUAL text reference check —
  // runs offline without an AliothMeta checkout so CI's `vendor provenance` step and
  // pre-commit hooks enforce it. Strict upstream source drift check remains
  // `node --import tsx scripts/check-knowledge-pack.ts --source-root <Meta>` (same
  // maintainer-local discipline as `sync:framework --check`, see header of sync-framework.ts).
  const kp = await checkKnowledgePack()
  for (const p of kp.problems) problems.push(`knowledge-pack: ${p}`)

  // Strict upstream source drift check runs only when an AliothMeta checkout is
  // present (maintainer machines); GitHub CI has no sibling checkout and skips.
  const upstreamSkills = path.join(META_ROOT, '.agents', 'skills')
  const hasUpstream =
    existsSync(upstreamSkills) && statSync(upstreamSkills).isDirectory()
  let upstreamNote: string
  if (hasUpstream) {
    const drift = checkKnowledgePackSourceDrift(META_ROOT)
    for (const p of drift.problems) problems.push(`knowledge-pack-upstream: ${p}`)
    upstreamNote = `upstream source drift checked (${drift.rows.length} skills, ${META_ROOT})`
  } else {
    upstreamNote = 'upstream source check skipped (no AliothMeta checkout)'
    console.log(upstreamNote)
  }

  if (problems.length > 0) {
    for (const p of problems) console.error(`✗ ${p}`)
    console.error(`\nvendor gate: ${problems.length} violation(s)`)
    process.exitCode = 1
    return
  }
  console.log(`vendor gate: OK (${diskFiles.length} files, LICENSE + NOTICE present, knowledge-pack ${kp.checkedSkills} skills OK; ${upstreamNote})`)
}

main().catch(error => {
  console.error(error)
  process.exitCode = 1
})
