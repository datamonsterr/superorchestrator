import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { Route, Routes } from 'react-router'
import { describe, expect, it } from 'vitest'
import { configureAxe } from 'vitest-axe'
import type { RunViewPublic } from '@/api/types'
import { renderWithProviders } from '@/test/render'
import { server } from '@/test/server'
import { RunsTreePage } from './RunsTreePage'

const axe = configureAxe({ rules: { 'color-contrast': { enabled: false } } })

const NOW = Date.now()
const iso = (offsetSec: number) => new Date(NOW + offsetSec * 1000).toISOString()

function makeRun(overrides: Partial<RunViewPublic> & { run_id: string }): RunViewPublic {
  return {
    session_id: 'sess-1',
    state: 'succeeded',
    harness: 'codex',
    account: 'codex-acc1',
    model: 'gpt-5',
    level: 'moderate',
    created_at: iso(-600),
    finished_at: null,
    cwd: '/work/alpha-app',
    parent_run: null,
    recent_events: [],
    depth: 0,
    usage: { cost: 0.25, input_tokens: 1000, output_tokens: 500 },
    ...overrides,
  }
}

function mockRuns(items: RunViewPublic[]) {
  server.use(http.get('/api/v1/runs', () => HttpResponse.json({ items, next_cursor: null })))
}

function renderPage() {
  return renderWithProviders(
    <main>
      <Routes>
        <Route path="/runs" element={<RunsTreePage />} />
        <Route path="/sessions/:sessionId/runs/:runId" element={<div>Timeline target</div>} />
      </Routes>
    </main>,
    { route: '/runs' },
  )
}

describe('RunsTreePage', () => {
  it('renders folders with totals and 3-level nested runs', async () => {
    mockRuns([
      makeRun({
        run_id: 'run-root',
        name: 'ship-auth',
        cwd: '/home/dev/alpha-app',
        state: 'running',
        created_at: iso(-900),
        usage: { cost: 0.5, input_tokens: 2000, output_tokens: 1000 },
      }),
      makeRun({
        run_id: 'run-child',
        name: 'impl-oauth',
        parent_run: 'run-root',
        cwd: '/home/dev/alpha-app',
        state: 'succeeded',
        created_at: iso(-700),
        usage: { cost: 0.3, input_tokens: 1500, output_tokens: 500 },
      }),
      makeRun({
        run_id: 'run-grand',
        name: 'oauth-tests',
        parent_run: 'run-child',
        cwd: '/home/dev/alpha-app',
        state: 'failed',
        created_at: iso(-500),
        usage: { cost: 0.2, input_tokens: 800, output_tokens: 200 },
      }),
      makeRun({
        run_id: 'run-beta',
        name: 'fix-billing',
        cwd: '/home/dev/beta-svc',
        state: 'succeeded',
        created_at: iso(-300),
        usage: { cost: 0.1, input_tokens: 400, output_tokens: 100 },
      }),
    ])

    renderPage()

    const alphaHeading = await screen.findByRole('heading', { level: 2, name: 'dev/alpha-app' })
    expect(alphaHeading).toHaveAttribute('title', '/home/dev/alpha-app')

    const alphaSection = alphaHeading.closest('section')!
    expect(within(alphaSection).getByText('3 runs')).toBeInTheDocument()
    expect(within(alphaSection).getByText('1 active')).toBeInTheDocument()
    expect(within(alphaSection).getByText('$1.00')).toBeInTheDocument()
    expect(within(alphaSection).getByText('6k tok')).toBeInTheDocument()

    expect(screen.getByText('ship-auth')).toBeInTheDocument()
    expect(screen.getByText('impl-oauth')).toBeInTheDocument()
    expect(screen.getByText('oauth-tests')).toBeInTheDocument()
    expect(screen.getByRole('heading', { level: 2, name: 'dev/beta-svc' })).toBeInTheDocument()
  })

  it('collapses child runs and shows subtree rollup', async () => {
    const user = userEvent.setup()
    mockRuns([
      makeRun({ run_id: 'run-root', name: 'parent-task', state: 'running', created_at: iso(-900) }),
      makeRun({
        run_id: 'run-child',
        name: 'child-task',
        parent_run: 'run-root',
        state: 'escalated',
        created_at: iso(-600),
        usage: { cost: 0.45, input_tokens: 1000, output_tokens: 500 },
      }),
    ])

    renderPage()
    await screen.findByText('child-task')

    const collapseBtn = screen.getByRole('button', { name: /Collapse children of parent-task/i })
    expect(collapseBtn).toHaveAttribute('aria-expanded', 'true')
    await user.click(collapseBtn)

    expect(collapseBtn).toHaveAttribute('aria-expanded', 'false')
    expect(screen.queryByText('child-task')).not.toBeInTheDocument()
    expect(screen.getByText(/1 sub-run/i)).toBeInTheDocument()
  })

  it('expands a row to show checkpoints with evidence, blockers, progress, check results, PR link, and timeline link', async () => {
    const user = userEvent.setup()
    mockRuns([
      makeRun({
        run_id: 'run-report-1',
        session_id: 'sess-42',
        name: 'deploy-check',
        state: 'escalated',
        result: {
          status: 'blocked',
          checkpoints: [
            { id: 'cp-1', text: 'Unit tests pass', met: true, evidence: '42/42 vitest green' },
            { id: 'cp-2', text: 'Migrations applied', met: false, evidence: 'Pending prod approval' },
          ],
          blockers: ['Missing prod DB credentials'],
          pr_url: 'https://github.com/org/repo/pull/99',
        },
        messages: [
          { id: 'm1', from_run: 'run-report-1', to_run: null, kind: 'progress', body: 'Step 1 complete', created_at: iso(-300) },
          { id: 'm2', from_run: 'run-report-1', to_run: null, kind: 'progress', body: 'Step 2 complete', created_at: iso(-200) },
          { id: 'm3', from_run: 'run-report-1', to_run: null, kind: 'progress', body: 'Step 3 blocked', created_at: iso(-100) },
          { id: 'm4', from_run: 'run-report-1', to_run: null, kind: 'progress', body: 'Oldest hidden step', created_at: iso(-400) },
        ],
        recent_events: [
          {
            id: 'ev-1',
            session_id: 'sess-42',
            run_id: 'run-report-1',
            ts: iso(-150),
            type: 'check_result',
            data: { name: 'typecheck', ok: true, detail: '0 errors' },
          },
          {
            id: 'ev-2',
            session_id: 'sess-42',
            run_id: 'run-report-1',
            ts: iso(-140),
            type: 'check_result',
            data: { name: 'e2e', ok: false, detail: '1 timeout' },
          },
        ],
      }),
    ])

    renderPage()
    const expandBtn = await screen.findByRole('button', { name: /Details for deploy-check/i })
    expect(expandBtn).toHaveAttribute('aria-expanded', 'false')
    await user.click(expandBtn)
    expect(expandBtn).toHaveAttribute('aria-expanded', 'true')

    expect(screen.getByText('1/2 met')).toBeInTheDocument()
    expect(screen.getByText('Unit tests pass')).toBeInTheDocument()
    expect(screen.getByText('42/42 vitest green')).toBeInTheDocument()
    expect(screen.getByText('Migrations applied')).toBeInTheDocument()
    expect(screen.getByText('Pending prod approval')).toBeInTheDocument()
    expect(screen.getByText('Missing prod DB credentials')).toBeInTheDocument()

    // Latest 3 progress messages shown, 4th oldest omitted
    expect(screen.getByText('Step 3 blocked')).toBeInTheDocument()
    expect(screen.getByText('Step 2 complete')).toBeInTheDocument()
    expect(screen.getByText('Step 1 complete')).toBeInTheDocument()
    expect(screen.queryByText('Oldest hidden step')).not.toBeInTheDocument()

    // Check results
    expect(screen.getByText('typecheck')).toBeInTheDocument()
    expect(screen.getByText('e2e')).toBeInTheDocument()

    // PR link
    const prLink = screen.getByRole('link', { name: /pull\/99|View PR/i })
    expect(prLink).toHaveAttribute('href', 'https://github.com/org/repo/pull/99')
    expect(prLink).toHaveAttribute('target', '_blank')
    expect(prLink).toHaveAttribute('rel', 'noopener noreferrer')

    // Timeline link
    const timelineLink = screen.getByRole('link', { name: /Open timeline/i })
    expect(timelineLink).toHaveAttribute('href', '/sessions/sess-42/runs/run-report-1')
  })

  it('hides checkpoint section cleanly when run has no report and shows short plain-string result', async () => {
    const user = userEvent.setup()
    mockRuns([
      makeRun({
        run_id: 'run-plain',
        name: 'plain-task',
        result: 'Linting passed with zero warnings.',
      }),
    ])

    renderPage()
    await user.click(await screen.findByRole('button', { name: /Details for plain-task/i }))

    expect(screen.queryByText(/Checkpoints/i)).not.toBeInTheDocument()
    expect(screen.queryByText(/undefined/i)).not.toBeInTheDocument()
    expect(screen.getByText('Linting passed with zero warnings.')).toBeInTheDocument()
  })

  it('renders stored run.report with null optional fields and enriches checkpoint text from run.checkpoints', async () => {
    const user = userEvent.setup()
    mockRuns([
      makeRun({
        run_id: 'run-stored-report',
        name: 'stored-report-task',
        state: 'succeeded',
        checkpoints: [{ id: 'cp-1', text: 'All unit tests pass' }],
        report: {
          status: 'done',
          checkpoints: [{ id: 'cp-1', met: true, evidence: 'vitest green' }],
          blockers: [],
          changed_files: ['web/src/App.tsx'],
          pr_url: null,
          tests: null,
          next: null,
          notes: null,
          source: 'clairic',
        },
        result: 'Raw text that should stay hidden when report is shown',
      }),
    ])

    renderPage()
    await user.click(await screen.findByRole('button', { name: /Details for stored-report-task/i }))

    expect(screen.getByText('done')).toBeInTheDocument()
    expect(screen.getByText('1/1 met')).toBeInTheDocument()
    expect(screen.getByText('All unit tests pass')).toBeInTheDocument()
    expect(screen.getByText('vitest green')).toBeInTheDocument()
    expect(screen.queryByText(/Raw text that should stay hidden/i)).not.toBeInTheDocument()
  })

  it('treats report status unknown as no structured report and falls back to raw result', async () => {
    const user = userEvent.setup()
    mockRuns([
      makeRun({
        run_id: 'run-unknown-report',
        name: 'unknown-report-task',
        state: 'succeeded',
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
        result: 'Plain text output from run',
      }),
    ])

    renderPage()
    await user.click(await screen.findByRole('button', { name: /Details for unknown-report-task/i }))

    expect(screen.queryByText(/^Report:/i)).not.toBeInTheDocument()
    expect(screen.queryByText(/Checkpoints/i)).not.toBeInTheDocument()
    expect(screen.getByText('Plain text output from run')).toBeInTheDocument()
  })

  it('filters by active-only toggle and folder text', async () => {
    const user = userEvent.setup()
    mockRuns([
      makeRun({ run_id: 'r-active', name: 'active-job', cwd: '/work/alpha', state: 'running' }),
      makeRun({ run_id: 'r-done', name: 'done-job', cwd: '/work/beta', state: 'succeeded' }),
    ])

    renderPage()
    await screen.findByText('active-job')
    expect(screen.getByText('done-job')).toBeInTheDocument()

    await user.click(screen.getByRole('switch', { name: /Active only/i }))
    expect(screen.getByText('active-job')).toBeInTheDocument()
    expect(screen.queryByText('done-job')).not.toBeInTheDocument()

    // Turn active-only back off and filter by folder text
    await user.click(screen.getByRole('switch', { name: /Active only/i }))
    expect(screen.getByText('done-job')).toBeInTheDocument()

    const folderInput = screen.getByRole('searchbox', { name: /Filter by folder/i })
    await user.type(folderInput, 'beta')
    expect(screen.queryByText('active-job')).not.toBeInTheDocument()
    expect(screen.getByText('done-job')).toBeInTheDocument()
  })

  it('renders empty state when there are no runs', async () => {
    mockRuns([])
    renderPage()
    expect(await screen.findByText(/No runs yet/i)).toBeInTheDocument()
  })

  it('renders error state with working retry button', async () => {
    let calls = 0
    server.use(
      http.get('/api/v1/runs', () => {
        calls++
        if (calls === 1) {
          return HttpResponse.json({ error: { code: -32004, message: 'supervisor down' } }, { status: 503 })
        }
        return HttpResponse.json({ items: [makeRun({ run_id: 'r1', name: 'recovered-run' })], next_cursor: null })
      }),
    )

    const user = userEvent.setup()
    renderPage()
    expect(await screen.findByRole('alert')).toBeInTheDocument()
    expect(screen.getByText(/Could not load runs/i)).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: /Retry/i }))
    await waitFor(() => expect(screen.getByText('recovered-run')).toBeInTheDocument())
  })

  it('has no axe accessibility violations', async () => {
    mockRuns([
      makeRun({
        run_id: 'r-axe-1',
        name: 'axe-root',
        state: 'running',
        result: {
          status: 'partial',
          checkpoints: [{ id: 'c1', text: 'Check A', met: true, evidence: 'ok' }],
        },
      }),
    ])

    renderPage()
    await screen.findByText('axe-root')
    const results = await axe(document.body)
    expect(results).toHaveNoViolations()
  })
})
