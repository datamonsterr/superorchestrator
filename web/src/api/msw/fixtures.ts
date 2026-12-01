import type {
  DeciderTestResult,
  DeciderView,
  AccountView,
  AgentDetail,
  AgentView,
  ConfigView,
  DailyUsage,
  DashboardView,
  DoctorReport,
  Event,
  EventType,
  Headroom,
  ImportCandidate,
  InsightsReport,
  LevelsView,
  MessageView,
  ModelCatalog,
  RouteRecord,
  RouteResult,
  RunViewPublic,
  SessionDetail,
  SessionSummary,
  StatusView,
  TranscriptLine,
  TreeRun,
  WorkflowRunDetail,
  WorkflowRunView,
  WorkflowSummary,
  WorktreeView,
} from '../types'

const T0 = Date.UTC(2026, 0, 1, 12, 0, 0)
const at = (min: number) => new Date(T0 + min * 60_000).toISOString()

export const headroom = (account: string, pool: string, five: number | null, weekly: number | null): Headroom => ({
  account,
  pool,
  five_hour_remaining_pct: five,
  five_hour_resets_at: five === null ? null : at(180),
  weekly_remaining_pct: weekly,
  weekly_resets_at: weekly === null ? null : at(60 * 72),
  status: five === null ? 'unknown' : five < 10 ? 'exhausted' : five < 30 ? 'low' : 'ok',
  source: five === null ? 'ledger' : 'probe',
  // Never observed is null on the wire, not the epoch.
  observed_at: five === null ? null : at(0),
})

export const accounts: AccountView[] = [
  {
    name: 'codex-acc1',
    harness: 'codex',
    signed_in: 'signed_in',
    enabled: true,
    cap: 2,
    active_runs: 1,
    priority: 1,
    pools: ['main'],
    headroom: [headroom('codex-acc1', 'main', 72, 61)],
  },
  {
    name: 'agy-acc1',
    harness: 'agy',
    signed_in: 'signed_out',
    enabled: true,
    cap: 1,
    active_runs: 0,
    priority: 2,
    pools: ['gemini', 'claude'],
    headroom: [headroom('agy-acc1', 'gemini', 40, 22), headroom('agy-acc1', 'claude', null, null)],
    flags: [{ pool: 'claude', until: at(300), reason: 'quota' }],
  },
  {
    name: 'claude-acc1',
    harness: 'claude',
    signed_in: 'signed_in',
    enabled: false,
    cap: 1,
    active_runs: 0,
    priority: 3,
    pools: ['main'],
    headroom: [headroom('claude-acc1', 'main', 5, 80)],
  },
]

export const levels: LevelsView = {
  levels: [
    { name: 'trivial', min: 0, max: 12, models: ['agy/gemini-3.8-flash-low/low', 'agy/gemini-3.8-flash-medium/medium'] },
    { name: 'simple', min: 13, max: 37, models: ['agy/gemini-3.8-flash-medium/medium', 'opencode/opencode/deepseek-v4.1-flash-free'] },
    { name: 'moderate', min: 38, max: 62, models: ['agy/gemini-3.8-flash-high/high', 'codex/gpt-6.1-sol/medium'] },
    { name: 'complex', min: 63, max: 87, models: ['agy/claude-sonnet-4-6/thinking', 'opencode/opencode/muse-spark-1.3', 'codex/gpt-6.1-sol/high'] },
    { name: 'expert', min: 88, max: 100, models: ['opencode/opencode/muse-spark-1.3', 'codex/gpt-6.1-sol/high', 'agy/claude-sonnet-4-6/thinking'] },
  ],
  routing_instruction: 'Prefer the first model of a level; fall back down the list when it has no headroom.',
  restart_required: false,
}

const bucket = (from: number, to: number, count: number) => ({ from, to, count })
const zeroOutcomes = { accepted: 0, rejected: 0, failed: 0, succeeded: 0, other: 0, escalated: 0, failover: 0 }

/** Insights over the levels above: history for trivial and complex, eval examples only for simple. */
export const insights: InsightsReport = {
  generated_at: at(-5),
  history_runs: 12,
  base_levels: levels.levels,
  levels: [
    {
      name: 'trivial', min: 0, max: 12, runs: 7,
      complexity_min: 3, complexity_median: 8, complexity_max: 12,
      buckets: [bucket(0, 4, 2), bucket(4, 8, 2), bucket(8, 12, 3)],
      outcomes: { ...zeroOutcomes, accepted: 5, succeeded: 1, failed: 1 },
      success_rate: 0.86, accepted_rate: 0.71, rejected_rate: 0, failed_rate: 0.14, succeeded_rate: 0.14, failover_rate: 0.14, escalated_rate: 0,
      median_duration_ms: 42_000,
      models: [
        { choice_id: 'agy/gemini-3.8-flash-low/low', runs: 5, success_rate: 0.8 },
        { choice_id: 'agy/gemini-3.8-flash-medium/medium', runs: 2, success_rate: 1 },
      ],
      examples: [
        { run_id: 'run-1', eval_id: null, excerpt: 'Fix the typo in the README title', complexity: 6, outcome: 'accepted', source: 'history', borderline: false },
        { run_id: null, eval_id: 'eval-trivial-1', excerpt: 'Rename a local variable', complexity: 11, outcome: null, source: 'eval', borderline: true },
      ],
    },
    {
      name: 'simple', min: 13, max: 37, runs: 0,
      complexity_min: null, complexity_median: null, complexity_max: null,
      buckets: [bucket(13, 25, 0), bucket(25, 37, 0)],
      outcomes: zeroOutcomes,
      success_rate: null, accepted_rate: null, rejected_rate: null, failed_rate: null, succeeded_rate: null, failover_rate: null, escalated_rate: null,
      median_duration_ms: null,
      models: [],
      examples: [{ run_id: null, eval_id: 'eval-simple-1', excerpt: 'Add a CLI flag with a test', complexity: 30, outcome: null, source: 'eval', borderline: false }],
    },
    {
      name: 'complex', min: 63, max: 87, runs: 5,
      complexity_min: 64, complexity_median: 72, complexity_max: 85,
      buckets: [bucket(63, 71, 2), bucket(71, 79, 2), bucket(79, 87, 1)],
      outcomes: { ...zeroOutcomes, accepted: 2, rejected: 1, failed: 1, succeeded: 1 },
      success_rate: 0.6, accepted_rate: 0.4, rejected_rate: 0.2, failed_rate: 0.2, succeeded_rate: 0.2, failover_rate: 0.2, escalated_rate: 0.2,
      median_duration_ms: 310_000,
      models: [{ choice_id: 'agy/claude-sonnet-4-6/thinking', runs: 5, success_rate: 0.6 }],
      examples: [{ run_id: 'run-2', eval_id: null, excerpt: 'Refactor the session store to stream events', complexity: 74, outcome: 'rejected', source: 'history', borderline: true }],
    },
  ],
  suggestions: [
    {
      id: 'promote-complex-0',
      rule: 'promote_model',
      level: 'complex',
      rationale: 'codex/gpt-6.1-sol/high succeeded more often than the first model of complex.',
      levels: levels.levels.map((l) =>
        l.name === 'complex' ? { ...l, models: ['codex/gpt-6.1-sol/high', 'agy/claude-sonnet-4-6/thinking', 'opencode/opencode/muse-spark-1.3'] } : l,
      ),
      diff: [
        { level: 'complex', field: 'models', before: 'agy/claude-sonnet-4-6/thinking, opencode/opencode/muse-spark-1.3, codex/gpt-6.1-sol/high', after: 'codex/gpt-6.1-sol/high, agy/claude-sonnet-4-6/thinking, opencode/opencode/muse-spark-1.3' },
      ],
    },
  ],
  unassigned_models: [{ harness: 'codex', model: 'gpt-5' }],
}

/** The distinct refs across levels, in level order (what `GET /harnesses` lists as `choices`). */
export const choiceRefs = (view: LevelsView): string[] => [...new Set(view.levels.flatMap((l) => l.models))]

export const evt = (id: string, type: EventType, run_id: string | null, min: number, data: unknown = {}, session = 'sess-1'): Event => ({
  id,
  session_id: session,
  run_id,
  ts: at(min),
  type,
  data,
})

export const runs: RunViewPublic[] = [
  {
    run_id: 'run-1',
    session_id: 'sess-1',
    state: 'running',
    harness: 'codex',
    account: 'codex-acc1',
    model: 'gpt-5',
    recent_events: [],
    usage: { input_tokens: 12000, output_tokens: 3400, cost: 0.42 },
    worktree: '/work/wt/run-1',
    branch: 'so/run-1',
    name: 'refactor-api',
    depth: 0,
    created_at: at(0),
    cwd: '/work/repo',
  },
  {
    run_id: 'run-2',
    session_id: 'sess-1',
    state: 'pending_review',
    harness: 'agy',
    account: 'agy-acc1',
    model: 'gemini-pro',
    recent_events: [],
    usage: { input_tokens: 5000, output_tokens: 900, cost: 0.12 },
    name: 'write-tests',
    depth: 1,
    parent_run: 'run-1',
    created_at: at(5),
    cwd: '/work/repo',
  },
]

/** Richer run tree for `GET /api/v1/runs` (3 folders, 3-level nesting, RunReport, plain result, checks, escalation). */
export const treeRuns: TreeRun[] = [
  {
    ...runs[0],
    level: 'complex',
    messages: [
      { id: 'tm-1', from_run: 'run-1', to_run: null, kind: 'progress', body: 'Extracted route handlers into modular controllers', created_at: at(2) },
      { id: 'tm-2', from_run: 'run-1', to_run: null, kind: 'progress', body: 'Updated OpenAPI schema and regenerated client types', created_at: at(4) },
    ],
    recent_events: [
      evt('tev-1', 'check_result', 'run-1', 3, { name: 'typecheck', ok: true, detail: '0 errors' }),
    ],
  },
  {
    ...runs[1],
    level: 'moderate',
    recent_events: [
      evt('tev-2', 'progress', 'run-2', 6, { step: 'unit tests', note: '18/20 passing' }),
      evt('tev-3', 'check_result', 'run-2', 7, { name: 'vitest', ok: true, detail: '20 passed' }),
    ],
  },
  {
    run_id: 'run-3',
    session_id: 'sess-1',
    state: 'succeeded',
    harness: 'claude',
    account: 'claude-acc1',
    model: 'claude-sonnet-4-6',
    level: 'simple',
    recent_events: [
      evt('tev-4', 'check_result', 'run-3', 8, { name: 'coverage', ok: true, detail: '94% statements' }),
    ],
    usage: { input_tokens: 2100, output_tokens: 640, cost: 0.05 },
    name: 'edge-case-fixtures',
    depth: 2,
    parent_run: 'run-2',
    created_at: at(6),
    finished_at: at(9),
    cwd: '/work/repo',
    result: {
      status: 'done',
      checkpoints: [
        { id: 'cp-fixtures', text: 'Add edge-case fixture payloads', met: true, evidence: 'Added 4 boundary fixtures in fixtures.ts' },
      ],
      tests: { passed: 12, failed: 0 },
    },
  },
  {
    run_id: 'run-4',
    session_id: 'sess-3',
    state: 'escalated',
    harness: 'codex',
    account: 'codex-acc1',
    model: 'gpt-6.1-sol',
    level: 'expert',
    name: 'stripe-webhook-sync',
    depth: 0,
    created_at: at(-20),
    cwd: '/work/billing-service',
    usage: { input_tokens: 18400, output_tokens: 4200, cost: 0.84 },
    result: {
      status: 'blocked',
      checkpoints: [
        { id: 'cp-sig', text: 'Verify webhook signature rotation', met: true, evidence: '14/14 signature tests pass' },
        { id: 'cp-idemp', text: 'Replay idempotency keys in staging', met: false, evidence: 'Staging webhook secret expired' },
      ],
      blockers: ['Staging STRIPE_WEBHOOK_SECRET requires rotation before replay check'],
      pr_url: 'https://github.com/superorchestrator/billing-service/pull/142',
      tests: { passed: 14, failed: 1 },
    },
    messages: [
      { id: 'tm-3', from_run: 'run-4', to_run: null, kind: 'progress', body: 'Implemented dual-secret signature verification', created_at: at(-18) },
      { id: 'tm-4', from_run: 'run-4', to_run: null, kind: 'progress', body: 'Ran local webhook replay suite (14/15 green)', created_at: at(-15) },
      { id: 'tm-5', from_run: 'run-4', to_run: null, kind: 'progress', body: 'Escalated: staging secret expired', created_at: at(-12) },
    ],
    recent_events: [
      evt('tev-5', 'check_result', 'run-4', -14, { name: 'cargo-test', ok: true, detail: '14 passed' }, 'sess-3'),
      evt('tev-6', 'check_result', 'run-4', -13, { name: 'staging-replay', ok: false, detail: '401 invalid signature' }, 'sess-3'),
    ],
  },
  {
    run_id: 'run-5',
    session_id: 'sess-2',
    state: 'succeeded',
    harness: 'opencode',
    account: 'oc-acc1',
    model: 'deepseek-v4.1-flash',
    level: 'trivial',
    name: 'update-cli-docs',
    depth: 0,
    created_at: at(-75),
    finished_at: at(-65),
    cwd: '/work/docs-site',
    usage: { input_tokens: 3200, output_tokens: 950, cost: 0.03 },
    recent_events: [],
    result: 'Updated CLI flags reference and verified all internal markdown links.',
  },
]

export const events: Event[] = [
  evt('ev-0001', 'run_queued', 'run-1', 0, { brief: 'Refactor the API' }),
  evt('ev-0002', 'run_started', 'run-1', 1),
  evt('ev-0003', 'state_changed', 'run-1', 1, { from: 'starting', to: 'running' }),
  evt('ev-0004', 'run_queued', 'run-2', 5, { brief: 'Write tests' }),
  evt('ev-0005', 'stall_detected', 'run-2', 9, { idle_ms: 60000 }),
  evt('ev-0006', 'escalated', 'run-2', 12, { reason: 'stalled after 3 nudges' }),
]

export const sessions: SessionSummary[] = [
  { id: 'sess-1', kind: 'orchestrator', client: 'claude-code', cwd: '/work/repo', started_at: at(0), status: 'active', run_count: 2, cost: 0.54 },
  { id: 'sess-2', kind: 'interactive', client: 'codex-acc1', cwd: '/work/other', account: 'codex-acc1', started_at: at(-90), ended_at: at(-60), status: 'done', run_count: 0, cost: 0.1 },
  { id: 'sess-3', kind: 'orchestrator', client: 'claude-code', cwd: '/work/repo', started_at: at(-300), ended_at: at(-280), status: 'failed', run_count: 1, cost: 1.2 },
]

export const sessionDetail: SessionDetail = { ...sessions[0], runs }

export const messages: MessageView[] = [
  { id: 'msg-1', from_run: 'run-1', to_run: 'run-2', kind: 'message', body: 'Please add tests for the new handler.', created_at: at(5) },
  { id: 'msg-2', from_run: 'run-2', to_run: 'run-1', kind: 'question', body: 'Which fixture should I use?', created_at: at(8) },
]

export const routeResult: RouteResult = {
  choice_id: 'codex/gpt-6.1-sol/high',
  harness: 'codex',
  account: 'codex-acc1',
  model: 'gpt-6.1-sol',
  effort: 'high',
  source: 'jev',
  rationale: 'Refactoring benefits from the strongest coding model.',
  confidence: 0.82,
  complexity: 82.5,
  level: 'high',
  probabilities: { '0': 0, '1': 0.03, '2': 0.15, '3': 0.62, '4': 0.2 },
  usage: { input_tokens: 800, output_tokens: 40, cost: 0.0004 },
  alternatives: [{ choice_id: 'agy/claude-sonnet-4-6/thinking', account: 'agy-acc1', score: 0.21 }],
  config_fingerprint: 'fp-1',
}

export const routeRecords: RouteRecord[] = [
  { ts: at(0), run_id: 'run-1', prompt_excerpt: 'Refactor the API...', result: routeResult },
  { ts: at(5), run_id: 'run-2', prompt_excerpt: 'Write tests...', result: { ...routeResult, choice_id: 'agy/gemini-3.8-flash-high/high', harness: 'agy', account: 'agy-acc1', model: 'gemini-3.8-flash-high', source: 'heuristic' } },
]

export const transcript: TranscriptLine[] = [
  { offset: 0, role: 'user', text: 'Refactor the API handlers.' },
  { offset: 27, role: 'assistant', text: 'Reading the handlers first.' },
  { offset: 55, role: 'tool', text: 'read_file src/api.rs', tool: { name: 'read_file', ok: true } },
]

export const daily: DailyUsage[] = Array.from({ length: 30 }, (_, i) => ({
  day: new Date(T0 - (29 - i) * 86_400_000).toISOString().slice(0, 10),
  input_tokens: 100_000 + i * 5000,
  output_tokens: 20_000 + i * 1000,
  cost: 1 + (i % 7) * 0.5,
  by_account: { 'codex-acc1': 0.6 + (i % 5) * 0.2, 'agy-acc1': 0.4 + (i % 3) * 0.1 },
}))

export const status: StatusView = { pid: 4242, version: '0.1.0', uptime_s: 10_800, sessions: 3, active_runs: 3, caps: { global: 8 } }

export const dashboard: DashboardView = {
  status,
  accounts,
  live_runs: runs,
  escalations: [events[5]],
  daily,
}

export const doctor: DoctorReport = {
  ok: false,
  checks: [
    { name: 'supervisor socket', ok: true, status: 'ok', detail: 'reachable' },
    { name: 'codex binary', ok: true, status: 'ok', detail: '/usr/bin/codex' },
    { name: 'agy binary', ok: false, status: 'fail', detail: 'not found on PATH' },
  ],
}

export const models: ModelCatalog = {
  refreshed_at: at(-10),
  models: [
    { harness: 'codex', id: 'gpt-5', efforts: ['low', 'medium', 'high'], cost: '$$', tier: 'high' },
    { harness: 'agy', id: 'gemini-pro', efforts: [], cost: '$', tier: 'mid' },
  ],
}

export const worktrees: WorktreeView[] = [
  { path: '/work/wt/run-1', branch: 'so/run-1', run_id: 'run-1', size_bytes: 12_345_678, orphaned: false },
  { path: '/work/wt/old', branch: 'so/old', run_id: 'run-0', size_bytes: 2_000_000, orphaned: true },
]

export const scanCandidates: ImportCandidate[] = [{ harness: 'codex', name: 'codex-acc9', home: '/home/me/.codex-acc9' }]

const agentSource = (name: string, description: string, body = 'Review carefully.') =>
  `---\nname: ${name}\ndescription: ${description}\n---\n${body}\n`

export const agents: AgentDetail[] = [
  {
    name: 'reviewer',
    description: 'Reviews diffs for bugs',
    path: '/home/me/.config/superorchestrator/agents/reviewer/AGENT.md',
    origin: 'user',
    read_only: false,
    redacted: false,
    source: agentSource('reviewer', 'Reviews diffs for bugs'),
  },
  {
    name: 'imported',
    description: 'Imported from .claude/agents',
    path: '/work/.claude/agents/imported.md',
    origin: 'claude',
    read_only: true,
    redacted: false,
    source: agentSource('imported', 'Imported from .claude/agents'),
  },
  {
    name: 'secretive',
    description: 'Has a secret in its file',
    path: '/home/me/.config/superorchestrator/agents/secretive/AGENT.md',
    origin: 'user',
    read_only: false,
    redacted: true,
    source: agentSource('secretive', 'Has a secret in its file', 'token: [REDACTED]'),
  },
]

export const agentViews: AgentView[] = [
  { name: 'reviewer', description: 'Reviews diffs for bugs', source: 'user', path: agents[0].path, harness: 'auto' },
  { name: 'imported', description: 'Imported from .claude/agents', source: 'claude', path: agents[1].path, harness: 'claude' },
  { name: 'secretive', description: 'Has a secret in its file', source: 'user', path: agents[2].path, harness: 'codex' },
]

export const workflows: WorkflowSummary[] = [
  { name: 'ship-feature', path: '/work/.superorchestrator/workflows/ship-feature.js', source: 'project' },
]

export const workflowRuns: WorkflowRunView[] = [
  { id: 'wf-1', name: 'ship-feature', state: 'running', started_at: at(0), session_id: 'sess-1' },
  { id: 'wf-0', name: 'ship-feature', state: 'succeeded', started_at: at(-120), finished_at: at(-90) },
]

export const workflowRunDetail: WorkflowRunDetail = {
  ...workflowRuns[0],
  steps: [
    { index: 0, name: 'plan', state: 'succeeded', run_id: 'run-1', started_at: at(0), finished_at: at(3) },
    { index: 1, name: 'implement', state: 'running', run_id: 'run-2', started_at: at(3) },
  ],
}

export const config: ConfigView = {
  platform: 'linux',
  restart_required: false,
  ui_token: { source: 'unset', name: null },
  openrouter_key: { source: 'env', name: 'OPENROUTER_API_KEY' },
  config: {
    limits: { global_cap: 8, max_children: 5 },
    runs: { stall_ms: 300_000, ask_timeout: '10m' },
    notifications: { desktop: false, discord_webhook_env: '', on: ['escalated'] },
    worktrees: { dir: '', branch_prefix: 'so/' },
    router: {
      policy: { min_confidence: 0.5, min_margin: 0.1 },
      levels: [
        { name: 'low', min: 0, max: 39, tier: 'fast' },
        { name: 'high', min: 40, max: 100, models: ['codex/gpt-6.1-sol/high', 'agy/claude-sonnet-4-6/thinking'] },
      ],
    },
    ui: { bind: '127.0.0.1', port: 7878, enabled: false },
    defaults: { harness: null, model: null, effort: null },
  },
}

export const decider: DeciderView = {
  endpoint: 'https://openrouter.ai/api/v1',
  model: 'openai/gpt-5-mini',
  fallback_model: 'google/gemini-3-flash',
  on_unreachable: 'heuristic',
  timeout: '20s',
  min_confidence: 0.45,
  min_margin: 0.15,
  effective: { primary: 'openai/gpt-5-mini', primary_source: 'config', fallback: 'google/gemini-3-flash', fallback_source: 'config' },
  env_overrides: [],
  key: { source: 'file', name: '/home/dev/.config/superorchestrator/decider.env', masked: '...a1b2' },
  suggestions: { model: 'openai/gpt-5-mini', fallback_model: 'google/gemini-3-flash' },
  restart_required: false,
}

export const deciderTest: DeciderTestResult = { ok: true, complexity: 62.5, level: 'high', confidence: 0.81, model: 'openai/gpt-5-mini', latency_ms: 412 }
