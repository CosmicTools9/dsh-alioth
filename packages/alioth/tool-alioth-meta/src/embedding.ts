/**
 * Semantic grounding for the entity registry: embeddings over registered
 * entity/field terms (Chinese + English + pinyin-free cross-lingual coverage)
 * with a disk cache under the env data root. The runtime model is
 * transformers.js + a multilingual embedding model (default Xenova/bge-small-zh-v1.5,
 * 512 dims); the endpoint defaults to the hf-mirror CDN (override with
 * `DSH_HF_ENDPOINT`). First use downloads the model and builds the index —
 * afterwards everything is offline.
 * @module @dsh-alioth/tool-alioth-meta/embedding
 */

import { createHash } from 'node:crypto'
import { mkdir, readFile, rename, writeFile } from 'node:fs/promises'
import { homedir } from 'node:os'
import path from 'node:path'
import { env as transformersEnv, pipeline } from '@huggingface/transformers'

export interface SemanticEntry {
  readonly kind: 'entity' | 'field'
  readonly table: string
  readonly name: string
  readonly title: string
}

export interface SemanticHit {
  readonly score: number
  readonly entry: SemanticEntry
}

export interface Embedder {
  /** Optional model identifier (used as semantic cache model tag when Embedder carries it). */
  readonly model?: string
  /**
   * 向量语义配置指纹（如模型+dtype+截断字符数）：纳入磁盘缓存命中键，避免不同量化/截断配置的向量混用。
   * 未提供时回退为 `model`。
   */
  readonly fingerprint?: string
  /** Embed texts, returning L2-normalized vectors. */
  embed(texts: readonly string[]): Promise<readonly Float32Array[]>
}

const DEFAULT_MODEL = 'Xenova/bge-small-zh-v1.5'
const DEFAULT_ENDPOINT = 'https://hf-mirror.com'
/** Per-ONNX-batch cap: one giant batch over ~15k registry terms allocates multi-GB attention tensors. */
const DEFAULT_BATCH_SIZE = 16
/**
 * 输入文本字符数硬截断（默认 128 字符）：transformers.js v4 的 `feature-extraction` pipeline 的 `_call`
 * 只解构 `{pooling, normalize, quantize, precision}`，tokenizer 固定 `padding:true, truncation:true` 而**不接收 max_length**
 * （见 `src/pipelines/feature-extraction.js:81-92`）。因此这里在传入 pipeline 前按字符数硬截断，
 * 真正保证单条文本 token 序列有界（128 字符对注册表 `标题 字段名 表名` 几乎零信息损失）。
 */
const DEFAULT_MAX_CHARS = 128
const DEFAULT_CACHE_DIR = path.join(homedir(), '.cache', 'dsh-alioth-embeddings')

interface ExtractorOutput {
  readonly data: Float32Array | readonly number[]
  readonly dims?: readonly number[]
}

type ExtractorFn = (
  texts: readonly string[],
  options: { pooling: string; normalize: boolean },
) => Promise<ExtractorOutput>

interface SharedSession {
  readonly extract: ExtractorFn
  /** Serializes ONNX batch execution across every embedder sharing this session. */
  tail: Promise<void>
}

interface TransformersEmbedderOptions {
  readonly batchSize?: number
  readonly maxChars?: number
  readonly dtype?: string
  readonly cacheDir?: string
  /** DI seam for tests: supply the feature-extraction function without downloading/loading ONNX. */
  readonly extractor?: ExtractorFn
}

function boundedEnvInt(name: string, fallback: number, min: number): number {
  const raw = process.env[name]
  if (raw === undefined || raw.trim() === '') return fallback
  const parsed = Number(raw)
  return Number.isInteger(parsed) && parsed >= min ? parsed : fallback
}

function loadSharedSession(model: string, endpoint: string, dtype: string, cacheDir: string): Promise<SharedSession> {
  transformersEnv.remoteHost = endpoint
  const attempt = (activeDtype: string): Promise<SharedSession> =>
    pipeline('feature-extraction', model, { dtype: activeDtype, cache_dir: cacheDir } as Parameters<typeof pipeline>[2])
      .then(loaded => ({ extract: loaded as unknown as ExtractorFn, tail: Promise.resolve() }))
      .catch((error: unknown) => {
        // Local custom models or mirrors may only ship model.onnx (no _quantized variant): retry fp32 once.
        if (activeDtype !== 'fp32') return attempt('fp32')
        throw error
      })
  return attempt(dtype)
}

/** Human-readable search text for one registry entry. */
export function entryText(entry: SemanticEntry): string {
  return entry.kind === 'entity'
    ? `${entry.name} ${entry.table}`
    : `${entry.title} ${entry.name} ${entry.table}`
}

function normalize(vector: Float32Array): Float32Array {
  let norm = 0
  for (const value of vector) {
    norm += value * value
  }
  norm = Math.sqrt(norm) || 1
  const out = new Float32Array(vector.length)
  for (let index = 0; index < vector.length; index += 1) {
    out[index] = (vector[index] ?? 0) / norm
  }
  return out
}

interface CachedSessionSlot {
  readonly ready: Promise<SharedSession>
}

const sharedSessions = new Map<string, CachedSessionSlot>()

/**
 * transformers.js feature-extraction embedder.
 * The model resolves in this order: `DSH_EMBEDDING_MODEL` (local model directory or HF model id) →
 * `DSH_HF_ENDPOINT` mirror → hf-mirror default. A local path makes the
 * semantic library fully offline (semantic library = dict snapshots + model
 * files, shipped with the release).
 *
 * 内存硬边界：
 * - 固定按 `batchSize`（默认 16）切批 + 入批前按 `maxChars`（默认 128 字符）硬截断文本，再交 ONNX 推理，
 *   绝不把上万条注册表词条合成单个巨型 batch（原实现一次 `extract` 传入全部词条 + fp32，容器 RSS 峰值达 ~11.8GB 被 OOM kill）；
 * - 同一 ONNX session 的所有 `extract` 批经共享 promise 链串行执行，并发查询也不会叠出多个大 batch；
 * - ONNX session 按 `(model, endpoint, dtype, cacheDir)` 进程内复用，不在每次工具调用时重载模型；
 * - `cacheDir` 默认指向用户可写的 `~/.cache/dsh-alioth-embeddings`（可用 `DSH_EMBEDDING_CACHE_DIR` 覆盖），
 *   避免默认写到属 root 的包目录（镜像内 node 用户无法写 `/app/node_modules/.../.cache`）。
 */
export class TransformersEmbedder implements Embedder {
  readonly model: string
  private readonly ready: Promise<SharedSession>
  readonly fingerprint: string
  private readonly batchSize: number
  private readonly maxChars: number

  constructor(
    model: string = process.env.DSH_EMBEDDING_MODEL ?? DEFAULT_MODEL,
    endpoint: string = process.env.DSH_HF_ENDPOINT ?? DEFAULT_ENDPOINT,
    options: TransformersEmbedderOptions = {},
  ) {
    this.model = model
    this.batchSize = options.batchSize ?? boundedEnvInt('DSH_EMBEDDING_BATCH_SIZE', DEFAULT_BATCH_SIZE, 1)
    this.maxChars = options.maxChars ?? boundedEnvInt('DSH_EMBEDDING_MAX_CHARS', DEFAULT_MAX_CHARS, 8)
    const dtypeSpec = options.dtype ?? process.env.DSH_EMBEDDING_DTYPE ?? 'q8'
    this.fingerprint = `${model}|dtype=${dtypeSpec}|maxChars=${this.maxChars}|pool=mean`
    const cacheDir = options.cacheDir ?? process.env.DSH_EMBEDDING_CACHE_DIR ?? DEFAULT_CACHE_DIR
    if (options.extractor !== undefined) {
      this.ready = Promise.resolve({ extract: options.extractor, tail: Promise.resolve() })
      return
    }
    const key = `${model}\n${endpoint}\n${dtypeSpec}\n${cacheDir}`
    const existing = sharedSessions.get(key)
    if (existing !== undefined) {
      this.ready = existing.ready
      return
    }
    const entry: CachedSessionSlot = {
      ready: loadSharedSession(model, endpoint, dtypeSpec, cacheDir).catch(error => {
        sharedSessions.delete(key)
        throw error
      }),
    }
    sharedSessions.set(key, entry)
    this.ready = entry.ready
  }

  async embed(texts: readonly string[]): Promise<readonly Float32Array[]> {
    if (texts.length === 0) return []
    const session = await this.ready
    // Enqueue on the shared session so concurrent callers never overlap ONNX batches.
    const run = session.tail.then(async () => {
      const vectors: Float32Array[] = []
      for (let start = 0; start < texts.length; start += this.batchSize) {
        const batch = texts
          .slice(start, start + this.batchSize)
          .map(text => (text.length > this.maxChars ? text.slice(0, this.maxChars) : text))
        const output = await session.extract(batch, { pooling: 'mean', normalize: false })
        const data = output.data
        const dims = output.dims
        const dimension = dims?.at(-1) ?? Math.floor(data.length / batch.length)
        for (let index = 0; index < batch.length; index += 1) {
          const offset = index * dimension
          const slice = data instanceof Float32Array ? data.subarray(offset, offset + dimension) : Float32Array.from(data.slice(offset, offset + dimension))
          vectors.push(normalize(slice))
        }
      }
      return vectors
    })
    session.tail = run.then(() => undefined, () => undefined)
    return run
  }
}

interface SemanticIndexMeta {
  readonly model: string
  /** 向量配置指纹（dtype/maxChars/pool/model）；旧缓存无此字段视为失配并重建。 */
  readonly fingerprint?: string
  readonly entriesHash: string
  readonly count: number
  readonly dimension: number
}

export interface SemanticIndex {
  readonly meta: SemanticIndexMeta
  readonly entries: readonly SemanticEntry[]
  readonly vectors: Float32Array
  /** Cosine search (vectors pre-normalized → dot product), top-k by kind filter. */
  search(query: string, topK: number, kind?: 'entity' | 'field'): Promise<readonly SemanticHit[]>
}

function hashEntries(entries: readonly SemanticEntry[]): string {
  const digest = createHash('sha1')
  for (const entry of entries) {
    digest.update(`${entry.kind}|${entry.table}|${entry.name}|${entry.title}\n`)
  }
  return digest.digest('hex').slice(0, 16)
}

/**
 * Build or load the semantic index for `entries` under `dataRoot/semantic/`.
 * Cache is keyed by the entries hash; a changed registry re-embeds. `force`
 * skips the cache check and re-embeds unconditionally (the explicit rebuild
 * path for the maintenance tool).
 */
const inFlightBuilds = new Map<string, Promise<SemanticIndex>>()

export async function ensureSemanticIndex(
  dataRoot: string,
  entries: readonly SemanticEntry[],
  embedder: Embedder,
  model: string = embedder.model ?? DEFAULT_MODEL,
  force: boolean = false,
): Promise<SemanticIndex> {
  const dir = path.join(dataRoot, 'semantic')
  const metaFile = path.join(dir, 'meta.json')
  const entriesFile = path.join(dir, 'entries.json')
  const vectorsFile = path.join(dir, 'vectors.bin')
  const entriesHash = hashEntries(entries)
  const fingerprint = embedder.fingerprint ?? model
  if (!force) {
    try {
      const meta = JSON.parse(await readFile(metaFile, 'utf8')) as SemanticIndexMeta
      if (meta.entriesHash === entriesHash && meta.model === model && meta.fingerprint === fingerprint) {
        const cachedEntries = JSON.parse(await readFile(entriesFile, 'utf8')) as SemanticEntry[]
        const buffer = await readFile(vectorsFile)
        // Validate byte size before constructing Float32Array (partial write / mismatched dim would throw RangeError).
        if (cachedEntries.length === meta.count && buffer.byteLength === meta.count * meta.dimension * 4) {
          const flat = new Float32Array(buffer.buffer, buffer.byteOffset, buffer.byteLength / 4)
          return {
            meta,
            entries: cachedEntries,
            vectors: flat,
            search: makeSearch(cachedEntries, flat, embedder),
          }
        }
      }
    } catch {
      // Missing or stale cache: rebuild below.
    }
  }

  const build = async (): Promise<SemanticIndex> => {
    await mkdir(dir, { recursive: true })
    const texts = entries.map(entryText)
    const vectors = await embedder.embed(texts)
    const dimension = vectors[0]?.length ?? 0
    const flat = new Float32Array(entries.length * dimension)
    vectors.forEach((vector, index) => {
      flat.set(vector, index * dimension)
    })
    const meta: SemanticIndexMeta = { model, fingerprint, entriesHash, count: entries.length, dimension }
    const tmpSuffix = `.${process.pid}.${Date.now()}.tmp`
    // Write payloads first and meta LAST via atomic rename so meta.json never blesses a partial cache.
    await writeFile(`${vectorsFile}${tmpSuffix}`, Buffer.from(flat.buffer, flat.byteOffset, flat.byteLength))
    await writeFile(`${entriesFile}${tmpSuffix}`, `${JSON.stringify(entries, null, 2)}\n`)
    await writeFile(`${metaFile}${tmpSuffix}`, `${JSON.stringify(meta, null, 2)}\n`)
    await rename(`${vectorsFile}${tmpSuffix}`, vectorsFile)
    await rename(`${entriesFile}${tmpSuffix}`, entriesFile)
    await rename(`${metaFile}${tmpSuffix}`, metaFile)
    return { meta, entries, vectors: flat, search: makeSearch(entries, flat, embedder) }
  }

  if (force) return build()
  const key = `${dir}\n${model}\n${fingerprint}\n${entriesHash}`
  const existing = inFlightBuilds.get(key)
  if (existing !== undefined) return existing
  const promise = build().finally(() => {
    inFlightBuilds.delete(key)
  })
  inFlightBuilds.set(key, promise)
  return promise
}

function makeSearch(
  entries: readonly SemanticEntry[],
  vectors: Float32Array,
  embedder: Embedder,
) {
  return async (query: string, topK: number, kind?: 'entity' | 'field'): Promise<readonly SemanticHit[]> => {
    if (topK < 1) return []
    const queryVectors = await embedder.embed([query])
    const queryVector = queryVectors[0]
    if (queryVector === undefined) {
      return []
    }
    const dimension = queryVector.length
    // Bounded insertion into a topK-sized list (<= 50 items) instead of allocating + sorting N hit objects per query.
    const top: Array<{ score: number; index: number }> = []
    for (let index = 0; index < entries.length; index += 1) {
      const entry = entries[index]
      if (entry === undefined) continue
      if (kind !== undefined && entry.kind !== kind) {
        continue
      }
      const score = dotProduct(queryVector, vectors, index * dimension, dimension)
      if (top.length >= topK) {
        const worst = top[top.length - 1]
        if (worst !== undefined && score <= worst.score) continue
      }
      let insertAt = top.length
      while (insertAt > 0 && (top[insertAt - 1]?.score ?? -Infinity) < score) insertAt -= 1
      top.splice(insertAt, 0, { score, index })
      if (top.length > topK) top.pop()
    }
    return top.map(({ score, index }) => {
      const entry = entries[index]
      if (entry === undefined) {
        throw new Error('semantic index: entry index out of range')
      }
      return { score, entry }
    })
  }
}

function dotProduct(query: Float32Array, vectors: Float32Array, offset: number, dimension: number): number {
  let dot = 0
  for (let d = 0; d < dimension; d += 1) {
    dot += (query[d] ?? 0) * (vectors[offset + d] ?? 0)
  }
  return dot
}
