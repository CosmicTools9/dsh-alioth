import { describe, expect, it, beforeAll, afterAll } from 'vitest'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import {
  ensureSemanticIndex,
  entryText,
  TransformersEmbedder,
  type Embedder,
  type SemanticEntry,
} from '../src/embedding.ts'

/** Deterministic embedder: each character contributes to a basis bucket. */
class FakeEmbedder implements Embedder {
  async embed(texts: readonly string[]): Promise<readonly Float32Array[]> {
    return texts.map(text => {
      const vector = new Float32Array(8)
      for (const ch of text) {
        const bucket = (ch.codePointAt(0) ?? 0) % 8
        vector[bucket] = (vector[bucket] ?? 0) + 1
      }
      const norm = Math.sqrt(vector.reduce((sum, value) => sum + value * value, 0)) || 1
      return vector.map(value => value / norm)
    })
  }
}

const ENTRIES: readonly SemanticEntry[] = [
  { kind: 'entity', table: 'zc_id_inve-money', name: '库存-账户金额', title: '' },
  { kind: 'entity', table: 'zc_id_inventory', name: '库存', title: '库存台账' },
  { kind: 'field', table: 'zc_id_inventory', name: 'qty', title: '数量' },
  { kind: 'field', table: 'zc_id_inventory', name: 'owner_qk_user', title: '负责人' },
  { kind: 'entity', table: 'zc_id_demand', name: '需求', title: '' },
]

describe('semantic embedding index', () => {
  let dataRoot: string

  beforeAll(async () => {
    dataRoot = await mkdtemp(path.join(tmpdir(), 'semantic-index-'))
  })

  afterAll(async () => {
    await rm(dataRoot, { recursive: true, force: true })
  })

  it('builds an index and searches by cosine similarity', async () => {
    const index = await ensureSemanticIndex(dataRoot, ENTRIES, new FakeEmbedder(), 'fake-model')
    expect(index.meta.count).toBe(5)
    expect(index.meta.dimension).toBe(8)
    const hits = await index.search('库存', 3)
    expect(hits).toHaveLength(3)
    expect(hits[0]?.entry.table).toBe('zc_id_inventory')
    // Scores come back sorted descending.
    const scores = hits.map(hit => hit.score)
    expect(scores).toEqual([...scores].sort((a, b) => b - a))
  })

  it('filters by kind', async () => {
    const index = await ensureSemanticIndex(dataRoot, ENTRIES, new FakeEmbedder(), 'fake-model')
    const fields = await index.search('数量', 5, 'field')
    expect(fields.every(hit => hit.entry.kind === 'field')).toBe(true)
    expect(fields[0]?.entry.name).toBe('qty')
  })

  it('reuses the disk cache when entries are unchanged', async () => {
    const first = await ensureSemanticIndex(dataRoot, ENTRIES, new FakeEmbedder(), 'fake-model')
    const second = await ensureSemanticIndex(dataRoot, ENTRIES, new FakeEmbedder(), 'fake-model')
    expect(second.meta.entriesHash).toBe(first.meta.entriesHash)
    const meta = JSON.parse(await readFile(path.join(dataRoot, 'semantic', 'meta.json'), 'utf8')) as { count: number }
    expect(meta.count).toBe(5)
  })

  it('rebuilds when the entry set changes', async () => {
    const changed: readonly SemanticEntry[] = [
      ...ENTRIES,
      { kind: 'entity', table: 'zc_id_new', name: '新实体', title: '' },
    ]
    const index = await ensureSemanticIndex(dataRoot, changed, new FakeEmbedder(), 'fake-model')
    expect(index.meta.count).toBe(6)
    const meta = JSON.parse(await readFile(path.join(dataRoot, 'semantic', 'meta.json'), 'utf8')) as { entriesHash: string }
    expect(index.meta.entriesHash).toBe(meta.entriesHash)
  })

  it('composes entry search text with name + table', () => {
    expect(entryText({ kind: 'entity', table: 'zc_id_inventory', name: '库存', title: '' }))
      .toContain('库存')
    expect(entryText({ kind: 'field', table: 'zc_id_inventory', name: 'qty', title: '数量' }))
      .toContain('数量')
  })

  it('normalizes embedder output to unit length', async () => {
    const vectors = await new FakeEmbedder().embed(['测试'])
    const vector = vectors[0]!
    const norm = Math.sqrt(Array.from(vector).reduce((sum, value) => sum + value * value, 0))
    expect(norm).toBeCloseTo(1, 5)
  })

  it('force re-embeds even when the cache is fresh', async () => {
    let embedCalls = 0
    const counting: Embedder = {
      embed: async texts => {
        embedCalls += 1
        return new FakeEmbedder().embed(texts)
      },
    }
    await ensureSemanticIndex(dataRoot, ENTRIES, counting, 'fake-model')
    expect(embedCalls).toBe(1)
    await ensureSemanticIndex(dataRoot, ENTRIES, counting, 'fake-model')
    expect(embedCalls).toBe(1) // cache hit: no re-embed
    await ensureSemanticIndex(dataRoot, ENTRIES, counting, 'fake-model', true)
    expect(embedCalls).toBe(2) // force: re-embed regardless of the cache
  })

  it('concurrent cache-miss builds share one in-flight embedding run', async () => {
    let embedCalls = 0
    const counting: Embedder = {
      model: 'concurrent-model',
      embed: async texts => {
        embedCalls += 1
        await new Promise(resolve => setTimeout(resolve, 20))
        return new FakeEmbedder().embed(texts)
      },
    }
    const [a, b] = await Promise.all([
      ensureSemanticIndex(dataRoot, ENTRIES, counting, undefined, false),
      ensureSemanticIndex(dataRoot, ENTRIES, counting, undefined, false),
    ])
    expect(a.meta.model).toBe('concurrent-model')
    expect(b.meta.model).toBe('concurrent-model')
    expect(embedCalls).toBe(1)
  })

  it('rebuilds when cached vectors.bin byte length is corrupt instead of throwing', async () => {
    await ensureSemanticIndex(dataRoot, ENTRIES, new FakeEmbedder(), 'fake-model')
    const meta = JSON.parse(await readFile(path.join(dataRoot, 'semantic', 'meta.json'), 'utf8')) as { entriesHash: string }
    await writeFile(path.join(dataRoot, 'semantic', 'vectors.bin'), Buffer.alloc(8)) // truncated/corrupt
    const rebuilt = await ensureSemanticIndex(dataRoot, ENTRIES, new FakeEmbedder(), 'fake-model')
    expect(rebuilt.meta.entriesHash).toBe(meta.entriesHash)
    expect(rebuilt.vectors.length).toBe(ENTRIES.length * rebuilt.meta.dimension)
    expect((await rebuilt.search('库存', 2)).length).toBe(2)
  })

  it('rebuilds when embedder fingerprint (dtype/pool config) changes despite same model name and entries', async () => {
    let embedCalls = 0
    const countingWithFp = (fp: string): Embedder => ({
      model: 'same-model-name',
      fingerprint: fp,
      embed: async texts => {
        embedCalls += 1
        return new FakeEmbedder().embed(texts)
      },
    })
    await ensureSemanticIndex(dataRoot, ENTRIES, countingWithFp('dtype=q8'), undefined, false)
    expect(embedCalls).toBe(1)
    // Same model & entries, different dtype fingerprint: MUST NOT silently reuse q8 cache for fp32 queries.
    await ensureSemanticIndex(dataRoot, ENTRIES, countingWithFp('dtype=fp32'), undefined, false)
    expect(embedCalls).toBe(2)
    // Matching fingerprint hits cache without re-embedding.
    await ensureSemanticIndex(dataRoot, ENTRIES, countingWithFp('dtype=fp32'), undefined, false)
    expect(embedCalls).toBe(2)
  })
})

describe('TransformersEmbedder memory bounding', () => {
  it('chunks large text sets into bounded batches and actually truncates long input strings', async () => {
    const calls: Array<{ size: number; maxLen: number }> = []
    const model = `fake-chunk-model-${Date.now()}`
    const embedder = new TransformersEmbedder(model, 'https://example.invalid', {
      batchSize: 16,
      maxChars: 64,
      extractor: async (texts, opts) => {
        expect(opts).toEqual({ pooling: 'mean', normalize: false })
        calls.push({ size: texts.length, maxLen: Math.max(...texts.map(t => t.length)) })
        const data = new Float32Array(texts.length * 4)
        for (let i = 0; i < texts.length; i++) data[i * 4] = (texts[i]?.length ?? 1) + 1
        return { data, dims: [texts.length, 4] }
      },
    })
    expect(embedder.model).toBe(model)
    // 1,000 entries each 200 chars long: without real truncation pipeline tokenizer would pad to model max (512).
    const texts = Array.from({ length: 1000 }, (_, i) => `term-${i}-` + '长'.repeat(200))
    const vectors = await embedder.embed(texts)
    expect(vectors).toHaveLength(1000)
    expect(calls.length).toBe(Math.ceil(1000 / 16))
    expect(calls.every(call => call.size <= 16 && call.maxLen <= 64)).toBe(true)
    expect(embedder.fingerprint).toContain(`maxChars=64`)
    const norm = Math.sqrt(vectors[0]!.reduce((sum, v) => sum + v * v, 0))
    expect(norm).toBeCloseTo(1, 6)
    expect(await embedder.embed([])).toEqual([])
  })

  it('serializes concurrent embed() calls so ONNX batches never overlap', async () => {
    let active = 0
    let maxActive = 0
    const embedder = new TransformersEmbedder(`fake-serial-model-${Date.now()}`, 'https://example.invalid', {
      batchSize: 8,
      extractor: async texts => {
        active += 1
        maxActive = Math.max(maxActive, active)
        await new Promise(resolve => setTimeout(resolve, 5))
        active -= 1
        const data = new Float32Array(texts.length * 2).fill(1)
        return { data, dims: [texts.length, 2] }
      },
    })
    const a = Array.from({ length: 24 }, (_, i) => `a-${i}`)
    const b = Array.from({ length: 24 }, (_, i) => `b-${i}`)
    const [va, vb] = await Promise.all([embedder.embed(a), embedder.embed(b)])
    expect(va).toHaveLength(24)
    expect(vb).toHaveLength(24)
    expect(maxActive).toBe(1)
  })
})
