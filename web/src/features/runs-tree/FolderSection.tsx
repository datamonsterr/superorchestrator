import { Folder } from 'lucide-react'
import { formatMoney, formatTokens } from '@/lib/format'
import type { RunFolder } from './model'
import { RunTreeRow } from './RunTreeRow'

interface Props {
  folder: RunFolder
  collapsedIds: ReadonlySet<string>
  expandedIds: ReadonlySet<string>
  onToggleCollapse: (runId: string) => void
  onToggleExpand: (runId: string) => void
}

/** One workspace folder section with summary totals and its run tree. */
export function FolderSection({ folder, collapsedIds, expandedIds, onToggleCollapse, onToggleExpand }: Props) {
  const headingId = `folder-${folder.cwd ?? 'none'}`
  const { totals } = folder

  return (
    <section aria-labelledby={headingId} className="min-w-0 overflow-hidden rounded-lg border border-border bg-card">
      <header className="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-muted/40 px-4 py-2.5">
        <div className="flex min-w-0 items-center gap-2">
          <Folder className="size-4 shrink-0 text-muted-foreground" aria-hidden />
          <h2 id={headingId} title={folder.cwd ?? undefined} className="truncate text-base font-semibold tracking-tight text-foreground">
            {folder.label}
          </h2>
        </div>
        <div className="flex flex-wrap items-center gap-3 text-xs text-muted-foreground tabular-nums">
          <span>
            {totals.runs} {totals.runs === 1 ? 'run' : 'runs'}
          </span>
          <span>{totals.active} active</span>
          <span className="font-medium text-foreground">{formatMoney(totals.cost)}</span>
          <span>{formatTokens(totals.tokens)} tok</span>
        </div>
      </header>

      <div
        className="hidden border-b border-border px-4 py-1.5 text-xs font-medium text-muted-foreground lg:grid lg:grid-cols-[minmax(0,2.2fr)_140px_minmax(0,1.6fr)_90px_90px_130px_auto] lg:gap-3"
        aria-hidden
      >
        <span>Run</span>
        <span>State</span>
        <span>Harness / Model</span>
        <span>Level</span>
        <span>Age</span>
        <span className="text-right">Cost / Tokens</span>
        <span className="text-right">Details</span>
      </div>

      <ul role="list" className="divide-y divide-border">
        {folder.roots.map((root) => (
          <RunTreeRow
            key={root.run.run_id}
            node={root}
            collapsedIds={collapsedIds}
            expandedIds={expandedIds}
            onToggleCollapse={onToggleCollapse}
            onToggleExpand={onToggleExpand}
          />
        ))}
      </ul>
    </section>
  )
}
