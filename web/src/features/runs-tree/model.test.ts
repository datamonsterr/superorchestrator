import { describe, expect, it } from 'vitest'
import type { RunViewPublic } from '@/api/types'
import {
  ageLabel,
  blockers,
  buildFolders,
  checkResults,
  getRunReport,
  latestProgress,
  parseRunReport,
} from './model'

const NOW = Date.UTC(2026, 5, 1, 12, 0, 0)
const iso = (offsetSec: number) => new Date(NOW + offsetSec * 1000).toISOString()

function makeRun(overrides: Partial<RunViewPublic> & { run_id: string }): RunViewPublic {
  return {
    session_id: 'sess-1',
    state: 'succeeded',
    created_at: iso(-600),
    finished_at: null,
    cwd: '/home/agent/dev/superorchestrator',
    parent_run: null,
    recent_events: [],
    depth: 0,
    usage: { cost: 0, input_tokens: 0, output_tokens: 0 },
    ...overrides,
  }
}

describe('buildFolders', () => {
  it('groups runs by cwd, maps null to "(no folder)", and uses last 2 path segments as label', () => {
    const runs: RunViewPublic[] = [
      makeRun({ run_id: 'r1', cwd: '/home/agent/dev/alpha', created_at: iso(-300) }),
      makeRun({ run_id: 'r2', cwd: '/home/agent/dev/alpha/', created_at: iso(-200) }),
      makeRun({ run_id: 'r3', cwd: null, created_at: iso(-100) }),
    ]

    const folders = buildFolders(runs, NOW)
    expect(folders).toHaveLength(2)

    const noFolder = folders.find((f) => f.cwd === null)
    expect(noFolder).toBeDefined()
    expect(noFolder?.label).toBe('(no folder)')
    expect(noFolder?.totals.runs).toBe(1)

    const alpha = folders.find((f) => f.cwd === '/home/agent/dev/alpha')
    expect(alpha).toBeDefined()
    expect(alpha?.label).toBe('dev/alpha')
    expect(alpha?.totals.runs).toBe(2)
  })

  it('nests runs 3 deep, sorts children by created_at asc and roots newest first', () => {
    const runs: RunViewPublic[] = [
      makeRun({ run_id: 'root-old', created_at: iso(-1000) }),
      makeRun({ run_id: 'child-b', parent_run: 'root-old', created_at: iso(-800) }),
      makeRun({ run_id: 'child-a', parent_run: 'root-old', created_at: iso(-900) }),
      makeRun({ run_id: 'grandchild', parent_run: 'child-a', created_at: iso(-850) }),
      makeRun({ run_id: 'root-new', created_at: iso(-100) }),
    ]

    const [folder] = buildFolders(runs, NOW)
    expect(folder.roots.map((n) => n.run.run_id)).toEqual(['root-new', 'root-old'])

    const oldRoot = folder.roots[1]
    expect(oldRoot.children.map((c) => c.run.run_id)).toEqual(['child-a', 'child-b'])
    expect(oldRoot.children[0].children.map((g) => g.run.run_id)).toEqual(['grandchild'])
    expect(oldRoot.depth).toBe(0)
    expect(oldRoot.children[0].depth).toBe(1)
    expect(oldRoot.children[0].children[0].depth).toBe(2)
  })

  it('keeps children with different cwd under their parent folder and counts them in folder totals', () => {
    const runs: RunViewPublic[] = [
      makeRun({
        run_id: 'root',
        cwd: '/work/main',
        state: 'succeeded',
        created_at: iso(-500),
        usage: { cost: 0.5, input_tokens: 100, output_tokens: 50 },
      }),
      makeRun({
        run_id: 'wt-child',
        cwd: '/work/wt/child-1',
        parent_run: 'root',
        state: 'running',
        created_at: iso(-400),
        usage: { cost: 1.25, input_tokens: 200, output_tokens: 100 },
      }),
      makeRun({
        run_id: 'sub-grandchild',
        cwd: '/work/wt/child-1/subdir',
        parent_run: 'wt-child',
        state: 'succeeded',
        created_at: iso(-300),
        usage: { cost: 0.25, input_tokens: 50, output_tokens: 50 },
      }),
    ]

    const folders = buildFolders(runs, NOW)
    expect(folders).toHaveLength(1)
    expect(folders[0].cwd).toBe('/work/main')
    expect(folders[0].roots.map((n) => n.run.run_id)).toEqual(['root'])
    expect(folders[0].roots[0].children.map((n) => n.run.run_id)).toEqual(['wt-child'])
    expect(folders[0].roots[0].children[0].children.map((n) => n.run.run_id)).toEqual(['sub-grandchild'])
    expect(folders[0].totals).toEqual({ runs: 3, active: 1, cost: 2.0, tokens: 550 })
  })

  it('places a child whose parent is missing from the list as a root in its own cwd folder', () => {
    const runs: RunViewPublic[] = [
      makeRun({ run_id: 'missing-parent-child', cwd: '/work/main', parent_run: 'does-not-exist', created_at: iso(-300) }),
    ]

    const folders = buildFolders(runs, NOW)
    expect(folders).toHaveLength(1)
    expect(folders[0].cwd).toBe('/work/main')
    expect(folders[0].roots.map((n) => n.run.run_id)).toEqual(['missing-parent-child'])
  })

  it('guards against self-parent and multi-node cycles without losing runs', () => {
    const runs: RunViewPublic[] = [
      makeRun({ run_id: 'self', parent_run: 'self', created_at: iso(-500) }),
      makeRun({ run_id: 'cyc-a', parent_run: 'cyc-b', created_at: iso(-400) }),
      makeRun({ run_id: 'cyc-b', parent_run: 'cyc-a', created_at: iso(-300) }),
    ]

    const [folder] = buildFolders(runs, NOW)
    const collected: string[] = []
    const walk = (nodes: typeof folder.roots) => {
      for (const n of nodes) {
        collected.push(n.run.run_id)
        walk(n.children)
      }
    }
    walk(folder.roots)
    expect(collected.sort()).toEqual(['cyc-a', 'cyc-b', 'self'])
  })

  it('rolls up subtree cost, active count, worst state, and folder totals, sorting active folders first', () => {
    const runs: RunViewPublic[] = [
      makeRun({
        run_id: 'inactive-recent',
        cwd: '/work/inactive',
        state: 'succeeded',
        created_at: iso(-10),
        usage: { cost: 1.5, input_tokens: 100, output_tokens: 50 },
      }),
      makeRun({
        run_id: 'parent',
        cwd: '/work/active',
        state: 'running',
        created_at: iso(-500),
        usage: { cost: 0.25, input_tokens: 10, output_tokens: 20 },
      }),
      makeRun({
        run_id: 'child',
        cwd: '/work/active',
        parent_run: 'parent',
        state: 'escalated',
        created_at: iso(-400),
        usage: { cost: 0.75, input_tokens: 30, output_tokens: 40 },
      }),
      makeRun({
        run_id: 'grandchild',
        cwd: '/work/active',
        parent_run: 'child',
        state: 'succeeded',
        created_at: iso(-300),
        usage: { cost: 0.5, input_tokens: 5, output_tokens: 5 },
      }),
    ]

    const folders = buildFolders(runs, NOW)
    expect(folders.map((f) => f.cwd)).toEqual(['/work/active', '/work/inactive'])

    const active = folders[0]
    expect(active.totals).toEqual({ runs: 3, active: 2, cost: 1.5, tokens: 110 })
    const root = active.roots[0]
    expect(root.subtreeCost).toBeCloseTo(1.5)
    expect(root.subtreeActiveCount).toBe(2)
    expect(root.worstState).toBe('escalated')
  })
})

describe('parseRunReport', () => {
  it('parses a valid report at top level and ignores unknown keys', () => {
    const report = parseRunReport({
      status: 'done',
      checkpoints: [{ id: 'cp1', text: 'Tests pass', met: true, evidence: 'vitest ok', extra: 1 }],
      blockers: ['waiting on review'],
      pr_url: 'https://github.com/org/repo/pull/42',
      tests: { passed: 10, failed: 0 },
      changed_files: ['src/a.ts'],
      next: 'merge',
      notes: 'all good',
      unknown_field: 'ignored',
    })

    expect(report).toEqual({
      status: 'done',
      checkpoints: [{ id: 'cp1', text: 'Tests pass', met: true, evidence: 'vitest ok' }],
      blockers: ['waiting on review'],
      pr_url: 'https://github.com/org/repo/pull/42',
      tests: { passed: 10, failed: 0 },
      changed_files: ['src/a.ts'],
      next: 'merge',
      notes: 'all good',
    })
  })

  it('accepts a report nested under result.report', () => {
    const report = parseRunReport({
      report: { status: 'partial', blockers: ['need schema'] },
    })
    expect(report).toEqual({ status: 'partial', blockers: ['need schema'] })
  })

  it('drops unsafe pr_url schemes while keeping the rest of the report', () => {
    const report = parseRunReport({
      status: 'done',
      pr_url: 'javascript:alert(1)',
    })
    expect(report).toEqual({ status: 'done' })
    expect(report?.pr_url).toBeUndefined()
  })

  it('accepts null for every optional field and treats null as absent while ignoring source', () => {
    const report = parseRunReport({
      status: 'done',
      checkpoints: [{ id: 'cp1', text: null, met: true, evidence: null }],
      blockers: null,
      pr_url: null,
      tests: null,
      changed_files: null,
      next: null,
      notes: null,
      source: 'clairic',
    })

    expect(report).toEqual({
      status: 'done',
      checkpoints: [{ id: 'cp1', met: true }],
    })
  })

  it('returns null for plain strings, null, or invalid objects', () => {
    expect(parseRunReport(null)).toBeNull()
    expect(parseRunReport(undefined)).toBeNull()
    expect(parseRunReport('just a plain string')).toBeNull()
    expect(parseRunReport(42)).toBeNull()
    expect(parseRunReport({ status: 'bogus' })).toBeNull()
    expect(parseRunReport({ foo: 'bar' })).toBeNull()
  })
})

describe('getRunReport', () => {
  it('prefers run.report over run.result and falls back to run.result for older runs', () => {
    const fromStored = getRunReport(
      makeRun({
        run_id: 'r1',
        report: {
          status: 'done',
          checkpoints: [{ id: 'cp1', met: true, evidence: 'ok' }],
          blockers: [],
          changed_files: [],
          pr_url: null,
          tests: null,
          next: null,
          notes: null,
          source: 'clairic',
        },
        result: 'Plain text result',
      }),
    )
    expect(fromStored).toEqual({
      status: 'done',
      checkpoints: [{ id: 'cp1', met: true, evidence: 'ok' }],
      blockers: [],
      changed_files: [],
    })

    const fromLegacyResult = getRunReport(
      makeRun({
        run_id: 'r2',
        result: { status: 'partial', next: 'finish tests' },
      }),
    )
    expect(fromLegacyResult).toEqual({ status: 'partial', next: 'finish tests' })
  })

  it('returns null when status is unknown', () => {
    const report = getRunReport(
      makeRun({
        run_id: 'r3',
        report: {
          status: 'unknown',
          checkpoints: [],
          blockers: [],
          changed_files: [],
          pr_url: null,
          tests: null,
          next: null,
          notes: null,
          source: 'none',
        },
        result: 'Raw fallback text',
      }),
    )
    expect(report).toBeNull()
  })
})

describe('latestProgress', () => {
  it('collects newest deduped progress texts from messages and recent_events', () => {
    const run = makeRun({
      run_id: 'r1',
      messages: [
        { id: 'm1', kind: 'progress', body: 'Step 1: init', created_at: iso(-300) },
        { id: 'm2', kind: 'message', body: 'Chat ignored', created_at: iso(-250) },
        { id: 'm3', kind: 'result', body: 'Final result', created_at: iso(-50) },
        { id: 'm4', kind: 'progress', body: 'Step 2: build', created_at: iso(-200) },
      ],
      recent_events: [
        { id: 'e1', session_id: 's1', run_id: 'r1', ts: iso(-100), type: 'progress', data: { step: 'tests', status: 'ok', note: 'all green' } },
        { id: 'e2', session_id: 's1', run_id: 'r1', ts: iso(-40), type: 'progress', data: { text: 'Final result' } },
      ],
    })

    expect(latestProgress(run, 3)).toEqual([
      'Final result',
      'tests: all green',
      'Step 2: build',
    ])
  })
})

describe('checkResults', () => {
  it('extracts latest check_result per name from recent_events', () => {
    const run = makeRun({
      run_id: 'r1',
      recent_events: [
        { id: 'e1', session_id: 's1', run_id: 'r1', ts: iso(-300), type: 'check_result', data: { name: 'lint', ok: false, detail: '1 error' } },
        { id: 'e2', session_id: 's1', run_id: 'r1', ts: iso(-200), type: 'check_result', data: { name: 'test', ok: true, detail: 'passed' } },
        { id: 'e3', session_id: 's1', run_id: 'r1', ts: iso(-100), type: 'check_result', data: { name: 'lint', ok: true, detail: '0 errors' } },
      ],
    })

    expect(checkResults(run)).toEqual([
      { name: 'test', ok: true, detail: 'passed' },
      { name: 'lint', ok: true, detail: '0 errors' },
    ])
  })
})

describe('blockers', () => {
  it('combines report blockers, blocked states, and unanswered questions', () => {
    const run = makeRun({
      run_id: 'r1',
      state: 'waiting',
      result: { status: 'blocked', blockers: ['Missing API key'] },
      messages: [
        { id: 'q1', kind: 'question', body: 'Which port?', created_at: iso(-300) },
        { id: 'a1', kind: 'answer', body: '8080', created_at: iso(-250) },
        { id: 'q2', kind: 'question', body: 'Deploy to prod?', created_at: iso(-100) },
      ],
    })

    const out = blockers(run)
    expect(out).toContain('Missing API key')
    expect(out.some((b) => b.includes('waiting'))).toBe(true)
    expect(out).toContain('Deploy to prod?')
    expect(out).not.toContain('Which port?')
  })
})

describe('ageLabel', () => {
  it('formats relative age using formatRelative and handles null/invalid', () => {
    expect(ageLabel(iso(-120), NOW)).toBe('2 minutes ago')
    expect(ageLabel(null, NOW)).toBe('unknown')
    expect(ageLabel(undefined, NOW)).toBe('unknown')
  })
})
