import '@/lib/zod-setup'
import { z } from 'zod'
import type { RunState, RunViewPublic } from '@/api/types'
import { formatRelative } from '@/lib/format'

const NO_FOLDER_LABEL = '(no folder)'

const TERMINAL_STATES: ReadonlySet<RunState> = new Set<RunState>(['succeeded', 'failed', 'cancelled'])

/** Severity rank (higher = worse) for rolling up worst state across a subtree. */
const STATE_SEVERITY: Record<RunState, number> = {
  escalated: 9,
  failed: 8,
  stalled: 7,
  waiting: 6,
  pending_review: 5,
  running: 4,
  starting: 3,
  queued: 2,
  cancelled: 1,
  succeeded: 0,
}

const BLOCKED_STATES: ReadonlySet<RunState> = new Set<RunState>(['escalated', 'stalled', 'waiting'])

export interface RunTreeNode {
  run: RunViewPublic
  depth: number
  children: RunTreeNode[]
  subtreeCost: number
  subtreeActiveCount: number
  worstState: RunState
  ageLabel: string
}

export interface FolderTotals {
  runs: number
  active: number
  cost: number
  tokens: number
}

export interface RunFolder {
  cwd: string | null
  label: string
  roots: RunTreeNode[]
  totals: FolderTotals
  lastActivityMs: number
}

export interface RunReportCheckpoint {
  id: string
  text?: string
  met: boolean
  evidence?: string
}

export interface RunReport {
  status: 'done' | 'blocked' | 'partial' | 'failed' | 'unknown'
  checkpoints?: RunReportCheckpoint[]
  blockers?: string[]
  pr_url?: string
  tests?: { passed: number; failed: number }
  changed_files?: string[]
  next?: string
  notes?: string
}

export interface CheckResultItem {
  name: string
  ok: boolean
  detail?: string
}

function isHttpUrl(value: string): boolean {
  try {
    const u = new URL(value)
    return u.protocol === 'http:' || u.protocol === 'https:'
  } catch {
    return false
  }
}

function opt<T extends z.ZodTypeAny>(schema: T) {
  return schema.nullish().transform((v) => (v === null ? undefined : v))
}

function stripUndefined<T extends Record<string, unknown>>(obj: T): T {
  const out = { ...obj }
  for (const key of Object.keys(out)) {
    if (out[key] === undefined) delete out[key]
  }
  return out
}

const checkpointSchema = z
  .object({
    id: z.string(),
    text: opt(z.string()),
    met: z.boolean(),
    evidence: opt(z.string()),
  })
  .transform(stripUndefined)

const runReportSchema = z.object({
  status: z.enum(['done', 'blocked', 'partial', 'failed', 'unknown']),
  checkpoints: opt(z.array(checkpointSchema)),
  blockers: opt(z.array(z.string())),
  pr_url: z
    .string()
    .nullish()
    .transform((v) => (v && isHttpUrl(v) ? v : undefined)),
  tests: opt(z.object({ passed: z.number(), failed: z.number() })),
  changed_files: opt(z.array(z.string())),
  next: opt(z.string()),
  notes: opt(z.string()),
})

/** Parses a structured RunReport from `result` or `result.report`, dropping unsafe `pr_url` schemes. */
export function parseRunReport(result: unknown): RunReport | null {
  if (!result || typeof result !== 'object') return null
  const direct = runReportSchema.safeParse(result)
  if (direct.success) return stripUndefined(direct.data)
  if ('report' in result && result.report && typeof result.report === 'object') {
    const nested = runReportSchema.safeParse(result.report)
    if (nested.success) return stripUndefined(nested.data)
  }
  return null
}

/** Returns the structured RunReport from `run.report` or legacy `run.result`, treating `unknown` status as absent. */
export function getRunReport(run: RunViewPublic): RunReport | null {
  const parsed = parseRunReport(run.report) ?? parseRunReport(run.result)
  if (!parsed || parsed.status === 'unknown') return null
  return parsed
}

function normalizeCwd(cwd: string | null | undefined): string | null {
  if (!cwd) return null
  const trimmed = cwd.replace(/[/\\]+$/, '')
  return trimmed || '/'
}

function folderLabel(cwd: string | null): string {
  if (cwd === null) return NO_FOLDER_LABEL
  const parts = cwd.split(/[/\\]/).filter(Boolean)
  if (parts.length === 0) return cwd
  return parts.slice(-2).join('/')
}

function parseMs(iso: string | null | undefined): number {
  if (!iso) return 0
  const ms = Date.parse(iso)
  return Number.isFinite(ms) ? ms : 0
}

function compareAsc(a: RunViewPublic, b: RunViewPublic): number {
  return parseMs(a.created_at) - parseMs(b.created_at) || a.run_id.localeCompare(b.run_id)
}

function compareDesc(a: RunViewPublic, b: RunViewPublic): number {
  return parseMs(b.created_at) - parseMs(a.created_at) || a.run_id.localeCompare(b.run_id)
}

function worstOf(a: RunState, b: RunState): RunState {
  return STATE_SEVERITY[a] >= STATE_SEVERITY[b] ? a : b
}

function buildForest(runs: RunViewPublic[], now: number): RunTreeNode[] {
  const byId = new Map(runs.map((r) => [r.run_id, r]))
  const childrenByParent = new Map<string, RunViewPublic[]>()
  const naturalRoots: RunViewPublic[] = []

  for (const r of runs) {
    const pid = r.parent_run
    if (pid && pid !== r.run_id && byId.has(pid)) {
      const list = childrenByParent.get(pid) ?? []
      list.push(r)
      childrenByParent.set(pid, list)
    } else {
      naturalRoots.push(r)
    }
  }

  const visited = new Set<string>()

  const buildNode = (run: RunViewPublic, depth: number): RunTreeNode => {
    visited.add(run.run_id)
    const rawChildren = (childrenByParent.get(run.run_id) ?? []).slice().sort(compareAsc)
    const children: RunTreeNode[] = []
    let subtreeCost = run.usage?.cost ?? 0
    let subtreeActiveCount = TERMINAL_STATES.has(run.state) ? 0 : 1
    let worstState = run.state

    for (const child of rawChildren) {
      if (visited.has(child.run_id)) continue
      const node = buildNode(child, depth + 1)
      children.push(node)
      subtreeCost += node.subtreeCost
      subtreeActiveCount += node.subtreeActiveCount
      worstState = worstOf(worstState, node.worstState)
    }

    return { run, depth, children, subtreeCost, subtreeActiveCount, worstState, ageLabel: ageLabel(run.created_at, now) }
  }

  const roots = naturalRoots.slice().sort(compareDesc).map((r) => buildNode(r, 0))

  // Promote any remaining unvisited runs (disconnected parent cycles) to roots.
  for (const r of runs.slice().sort(compareDesc)) {
    if (!visited.has(r.run_id)) {
      roots.push(buildNode(r, 0))
    }
  }

  return roots
}

function runActivityMs(run: RunViewPublic): number {
  let max = Math.max(parseMs(run.created_at), parseMs(run.finished_at))
  for (const ev of run.recent_events ?? []) {
    max = Math.max(max, parseMs(ev.ts))
  }
  return max
}

function collectSubtreeStats(node: RunTreeNode): { runs: number; tokens: number; lastActivityMs: number } {
  let runs = 1
  let tokens = (node.run.usage?.input_tokens ?? 0) + (node.run.usage?.output_tokens ?? 0)
  let lastActivityMs = runActivityMs(node.run)

  for (const child of node.children) {
    const sub = collectSubtreeStats(child)
    runs += sub.runs
    tokens += sub.tokens
    lastActivityMs = Math.max(lastActivityMs, sub.lastActivityMs)
  }

  return { runs, tokens, lastActivityMs }
}

/**
 * Builds a cycle-safe forest across all runs, then groups root ancestors by `cwd` into folders
 * so descendants with a different `cwd` stay under their root's folder and count in its totals.
 */
export function buildFolders(runs: RunViewPublic[], now: number): RunFolder[] {
  const allRoots = buildForest(runs, now)
  const grouped = new Map<string, { cwd: string | null; roots: RunTreeNode[] }>()

  for (const root of allRoots) {
    const cwd = normalizeCwd(root.run.cwd)
    const key = cwd ?? ''
    const bucket = grouped.get(key) ?? { cwd, roots: [] }
    bucket.roots.push(root)
    grouped.set(key, bucket)
  }

  const folders: RunFolder[] = []
  for (const { cwd, roots } of grouped.values()) {
    let runCount = 0
    let active = 0
    let cost = 0
    let tokens = 0
    let lastActivityMs = 0

    for (const root of roots) {
      const sub = collectSubtreeStats(root)
      runCount += sub.runs
      active += root.subtreeActiveCount
      cost += root.subtreeCost
      tokens += sub.tokens
      lastActivityMs = Math.max(lastActivityMs, sub.lastActivityMs)
    }

    folders.push({
      cwd,
      label: folderLabel(cwd),
      roots,
      totals: { runs: runCount, active, cost, tokens },
      lastActivityMs,
    })
  }

  folders.sort((a, b) => {
    const aActive = a.totals.active > 0 ? 1 : 0
    const bActive = b.totals.active > 0 ? 1 : 0
    if (aActive !== bActive) return bActive - aActive
    if (a.lastActivityMs !== b.lastActivityMs) return b.lastActivityMs - a.lastActivityMs
    return a.label.localeCompare(b.label)
  })

  return folders
}

function formatProgressEventData(data: unknown): string | null {
  if (typeof data === 'string') return data.trim() || null
  if (!data || typeof data !== 'object') return null
  const d = data as Record<string, unknown>
  for (const key of ['text', 'message', 'summary'] as const) {
    if (typeof d[key] === 'string' && d[key].trim()) return d[key].trim()
  }
  if (typeof d.step === 'string' && d.step.trim()) {
    const step = d.step.trim()
    if (typeof d.note === 'string' && d.note.trim()) return `${step}: ${d.note.trim()}`
    if (typeof d.status === 'string' && d.status.trim()) return `${step} (${d.status.trim()})`
    return step
  }
  return null
}

/** Returns the `n` newest deduped progress texts from messages (`progress`/`result`) and `progress` events. */
export function latestProgress(run: RunViewPublic, n = 3): string[] {
  const entries: { text: string; ts: number }[] = []

  for (const m of run.messages ?? []) {
    if (m.kind !== 'progress' && m.kind !== 'result') continue
    const text = m.body.trim()
    if (text) entries.push({ text, ts: parseMs(m.created_at) })
  }

  for (const ev of run.recent_events ?? []) {
    if (ev.type !== 'progress') continue
    const text = formatProgressEventData(ev.data)
    if (text) entries.push({ text, ts: parseMs(ev.ts) })
  }

  entries.sort((a, b) => b.ts - a.ts)

  const out: string[] = []
  const seen = new Set<string>()
  for (const entry of entries) {
    if (seen.has(entry.text)) continue
    seen.add(entry.text)
    out.push(entry.text)
    if (out.length >= n) break
  }
  return out
}

/** Extracts the latest `check_result` per check name from `recent_events`. */
export function checkResults(run: RunViewPublic): CheckResultItem[] {
  const events = (run.recent_events ?? [])
    .filter((ev) => ev.type === 'check_result')
    .slice()
    .sort((a, b) => parseMs(a.ts) - parseMs(b.ts))

  const byName = new Map<string, CheckResultItem>()
  for (const ev of events) {
    if (!ev.data || typeof ev.data !== 'object') continue
    const d = ev.data as Record<string, unknown>
    if (typeof d.ok !== 'boolean') continue
    const name =
      typeof d.name === 'string' && d.name.trim()
        ? d.name.trim()
        : typeof d.check === 'string' && d.check.trim()
          ? d.check.trim()
          : 'check'
    const item: CheckResultItem = { name, ok: d.ok }
    if (typeof d.detail === 'string' && d.detail.trim()) item.detail = d.detail.trim()
    // Re-insert so the map order reflects latest appearance.
    byName.delete(name)
    byName.set(name, item)
  }

  return [...byName.values()]
}

/** Collects report blockers, blocked run states, and unanswered question messages. */
export function blockers(run: RunViewPublic): string[] {
  const out: string[] = []
  const seen = new Set<string>()
  const push = (text: string) => {
    const trimmed = text.trim()
    if (trimmed && !seen.has(trimmed)) {
      seen.add(trimmed)
      out.push(trimmed)
    }
  }

  const report = getRunReport(run)
  for (const b of report?.blockers ?? []) push(b)

  if (BLOCKED_STATES.has(run.state)) {
    push(`Run is ${run.state}`)
  }

  const orderedMsgs = (run.messages ?? [])
    .slice()
    .sort((a, b) => parseMs(a.created_at) - parseMs(b.created_at))
  const unanswered: string[] = []
  for (const m of orderedMsgs) {
    if (m.kind === 'question') unanswered.push(m.body)
    else if (m.kind === 'answer' && unanswered.length > 0) unanswered.shift()
  }
  for (const q of unanswered) push(q)

  return out
}

/** Formats a relative age label from `createdAt` against `now`, delegating to `formatRelative`. */
export function ageLabel(createdAt: string | null | undefined, now: number): string {
  if (!createdAt) return 'unknown'
  return formatRelative(createdAt, now)
}
