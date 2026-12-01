import { AlertTriangle, Check, ExternalLink, X } from 'lucide-react'
import { Link } from 'react-router'
import type { RunViewPublic } from '@/api/types'
import { blockers, checkResults, getRunReport, latestProgress } from './model'

const EXCERPT_LIMIT = 240

function shortResultExcerpt(result: unknown): string | null {
  if (typeof result !== 'string') return null
  const trimmed = result.trim()
  if (!trimmed) return null
  return trimmed.length > EXCERPT_LIMIT ? `${trimmed.slice(0, EXCERPT_LIMIT)}…` : trimmed
}

/** Expanded detail panel for a single run: report checkpoints, blockers, progress, checks, and links. */
export function RunDetailsPanel({ run }: { run: RunViewPublic }) {
  const report = getRunReport(run)
  const checkpoints = report?.checkpoints ?? []
  const checkpointTextById = new Map((run.checkpoints ?? []).map((c) => [c.id, c.text]))
  const metCount = checkpoints.filter((c) => c.met).length
  const blockerList = blockers(run)
  const progressList = latestProgress(run, 3)
  const checks = checkResults(run)
  const rawExcerpt = report ? null : shortResultExcerpt(run.result)
  const timelineHref = `/sessions/${encodeURIComponent(run.session_id)}/runs/${encodeURIComponent(run.run_id)}`

  return (
    <div className="border-t border-border bg-muted/25 px-4 py-3 text-sm">
      <div className="flex flex-wrap items-center justify-between gap-2 pb-3">
        <div className="flex flex-wrap items-center gap-3 text-xs text-muted-foreground">
          <span className="font-mono">{run.run_id}</span>
          {report && (
            <span>
              Report: <span className="font-medium text-foreground">{report.status}</span>
            </span>
          )}
          {report?.tests && (
            <span className="tabular-nums">
              Tests: <span className="font-medium text-foreground">{report.tests.passed} passed</span>
              {report.tests.failed > 0 ? `, ${report.tests.failed} failed` : ''}
            </span>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-3">
          {report?.pr_url && (
            <a
              href={report.pr_url}
              target="_blank"
              rel="noopener noreferrer"
              className="inline-flex min-h-11 items-center gap-1 text-xs font-medium text-foreground underline-offset-4 hover:underline lg:min-h-0"
            >
              View PR
              <ExternalLink className="size-3.5" aria-hidden />
            </a>
          )}
          <Link
            to={timelineHref}
            className="inline-flex min-h-11 items-center gap-1 text-xs font-medium text-foreground underline-offset-4 hover:underline lg:min-h-0"
          >
            Open timeline
          </Link>
        </div>
      </div>

      <div className="grid gap-4 lg:grid-cols-2">
        {report && checkpoints.length > 0 && (
          <div>
            <div className="mb-1.5 flex items-baseline gap-2">
              <h3 className="text-xs font-medium text-muted-foreground">Checkpoints</h3>
              <span className="text-xs font-medium tabular-nums text-foreground">
                {metCount}/{checkpoints.length} met
              </span>
            </div>
            <ul className="space-y-1.5">
              {checkpoints.map((cp) => (
                <li key={cp.id} className="flex items-start gap-2 text-xs">
                  {cp.met ? (
                    <span className="mt-0.5 inline-flex shrink-0 items-center gap-1 text-foreground">
                      <Check className="size-3.5" aria-hidden />
                      <span className="sr-only">Met:</span>
                    </span>
                  ) : (
                    <span className="mt-0.5 inline-flex shrink-0 items-center gap-1 text-destructive">
                      <X className="size-3.5" aria-hidden />
                      <span className="sr-only">Unmet:</span>
                    </span>
                  )}
                  <div className="min-w-0">
                    <div className={cp.met ? 'text-foreground' : 'font-medium text-foreground'}>
                      {cp.text || checkpointTextById.get(cp.id) || cp.id}
                    </div>
                    {cp.evidence && <div className="break-words text-muted-foreground">{cp.evidence}</div>}
                  </div>
                </li>
              ))}
            </ul>
          </div>
        )}

        {rawExcerpt && (
          <div>
            <h3 className="mb-1 text-xs font-medium text-muted-foreground">Result</h3>
            <p className="break-words text-xs text-foreground">{rawExcerpt}</p>
          </div>
        )}

        {blockerList.length > 0 && (
          <div>
            <h3 className="mb-1.5 text-xs font-medium text-destructive">Blockers</h3>
            <ul className="space-y-1">
              {blockerList.map((b) => (
                <li key={b} className="flex items-start gap-1.5 text-xs text-foreground">
                  <AlertTriangle className="mt-0.5 size-3.5 shrink-0 text-destructive" aria-hidden />
                  <span className="break-words">{b}</span>
                </li>
              ))}
            </ul>
          </div>
        )}

        {progressList.length > 0 && (
          <div>
            <h3 className="mb-1.5 text-xs font-medium text-muted-foreground">Latest progress</h3>
            <ul className="space-y-1">
              {progressList.map((msg) => (
                <li key={msg} className="break-words text-xs text-foreground">
                  {msg}
                </li>
              ))}
            </ul>
          </div>
        )}

        {checks.length > 0 && (
          <div>
            <h3 className="mb-1.5 text-xs font-medium text-muted-foreground">Checks</h3>
            <ul className="space-y-1">
              {checks.map((ch) => (
                <li key={ch.name} className="flex items-start gap-2 text-xs">
                  {ch.ok ? (
                    <span className="inline-flex shrink-0 items-center gap-1 font-medium text-foreground">
                      <Check className="size-3.5" aria-hidden />
                      <span>Pass</span>
                    </span>
                  ) : (
                    <span className="inline-flex shrink-0 items-center gap-1 font-medium text-destructive">
                      <X className="size-3.5" aria-hidden />
                      <span>Fail</span>
                    </span>
                  )}
                  <span className="font-medium text-foreground">{ch.name}</span>
                  {ch.detail && <span className="break-words text-muted-foreground">{ch.detail}</span>}
                </li>
              ))}
            </ul>
          </div>
        )}
      </div>
    </div>
  )
}
