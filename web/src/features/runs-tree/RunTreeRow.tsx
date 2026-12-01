import { ChevronDown, ChevronRight } from 'lucide-react'
import { HarnessBadge } from '@/components/common/HarnessBadge'
import { StateBadge } from '@/components/common/StateBadge'
import { formatMoney, formatTokens } from '@/lib/format'
import type { RunTreeNode } from './model'
import { RunDetailsPanel } from './RunDetailsPanel'

interface Props {
  node: RunTreeNode
  collapsedIds: ReadonlySet<string>
  expandedIds: ReadonlySet<string>
  onToggleCollapse: (runId: string) => void
  onToggleExpand: (runId: string) => void
}

function countSubtreeRuns(node: RunTreeNode): number {
  let count = 0
  for (const child of node.children) {
    count += 1 + countSubtreeRuns(child)
  }
  return count
}

/** A single run row in the folder tree, with collapsible children and expandable details. */
export function RunTreeRow({ node, collapsedIds, expandedIds, onToggleCollapse, onToggleExpand }: Props) {
  const { run, depth, children } = node
  const hasChildren = children.length > 0
  const isCollapsed = collapsedIds.has(run.run_id)
  const isExpanded = expandedIds.has(run.run_id)
  const displayName = run.name?.trim() || run.run_id.slice(0, 8)
  const totalTokens = (run.usage?.input_tokens ?? 0) + (run.usage?.output_tokens ?? 0)
  const subRunCount = hasChildren ? countSubtreeRuns(node) : 0
  const desktopIndentPx = Math.min(depth, 6) * 20
  const mobileIndentPx = Math.min(depth, 4) * 12

  return (
    <li className="min-w-0">
      <div
        className="flex flex-col gap-2 px-3 py-2.5 lg:grid lg:grid-cols-[minmax(0,2.2fr)_140px_minmax(0,1.6fr)_90px_90px_130px_auto] lg:items-center lg:gap-3 lg:px-4 lg:py-2"
      >
        {/* Name & tree indentation */}
        <div className="flex min-w-0 items-center gap-1.5" style={{ paddingLeft: `${mobileIndentPx}px` }}>
          <div className="hidden lg:block lg:shrink-0" style={{ width: `${Math.max(0, desktopIndentPx - mobileIndentPx)}px` }} aria-hidden />
          {hasChildren ? (
            <button
              type="button"
              aria-expanded={!isCollapsed}
              aria-label={isCollapsed ? `Expand children of ${displayName}` : `Collapse children of ${displayName}`}
              onClick={() => onToggleCollapse(run.run_id)}
              className="inline-flex min-h-11 min-w-11 shrink-0 items-center justify-center rounded-md text-muted-foreground hover:bg-muted hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring lg:min-h-7 lg:min-w-7"
            >
              {isCollapsed ? <ChevronRight className="size-4" aria-hidden /> : <ChevronDown className="size-4" aria-hidden />}
            </button>
          ) : (
            <span className="inline-block w-6 shrink-0 lg:w-7" aria-hidden />
          )}

          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-2">
              <span
                className="truncate text-sm font-medium text-foreground"
                title={run.name ? `${run.name} (${run.run_id})` : run.run_id}
              >
                {displayName}
              </span>
              <span className="lg:hidden">
                <StateBadge state={run.state} />
              </span>
            </div>
            {isCollapsed && hasChildren && (
              <div className="mt-1 flex flex-wrap items-center gap-2 text-xs text-muted-foreground tabular-nums">
                <span>
                  {subRunCount} {subRunCount === 1 ? 'sub-run' : 'sub-runs'}
                </span>
                {node.subtreeActiveCount > 0 && <span>{node.subtreeActiveCount} active</span>}
                <span>{formatMoney(node.subtreeCost)}</span>
                <StateBadge state={node.worstState} className="text-[11px]" />
              </div>
            )}
          </div>
        </div>

        {/* Desktop state */}
        <div className="hidden lg:block">
          <StateBadge state={run.state} />
        </div>

        {/* Harness / account / model */}
        <div className="flex min-w-0 flex-wrap items-center gap-1.5 pl-8 text-xs text-muted-foreground lg:pl-0">
          {run.harness && <HarnessBadge harness={run.harness} />}
          {run.account && <span className="truncate">{run.account}</span>}
          {run.model && <span className="truncate font-mono text-[11px]">{run.model}</span>}
        </div>

        {/* Level */}
        <div className="flex items-center justify-between pl-8 text-xs text-muted-foreground lg:block lg:pl-0">
          <span className="lg:hidden">Level</span>
          <span className="text-foreground">{run.level ?? '—'}</span>
        </div>

        {/* Age */}
        <div className="flex items-center justify-between pl-8 text-xs text-muted-foreground tabular-nums lg:block lg:pl-0">
          <span className="lg:hidden">Age</span>
          <span>{node.ageLabel}</span>
        </div>

        {/* Cost / Tokens */}
        <div className="flex items-center justify-between pl-8 text-xs tabular-nums lg:block lg:pl-0 lg:text-right">
          <span className="text-muted-foreground lg:hidden">Usage</span>
          <div>
            <span className="font-medium text-foreground">{formatMoney(run.usage?.cost ?? 0)}</span>
            <span className="ml-1.5 text-muted-foreground">{formatTokens(totalTokens)} tok</span>
          </div>
        </div>

        {/* Details toggle */}
        <div className="flex justify-end pl-8 lg:pl-0">
          <button
            type="button"
            aria-expanded={isExpanded}
            aria-label={`Details for ${displayName}`}
            onClick={() => onToggleExpand(run.run_id)}
            className="inline-flex min-h-11 items-center gap-1 rounded-md border border-border px-3 text-xs font-medium text-foreground hover:bg-muted focus-visible:outline-2 focus-visible:outline-ring lg:min-h-7 lg:px-2.5"
          >
            {isExpanded ? 'Hide' : 'Details'}
          </button>
        </div>
      </div>

      {isExpanded && <RunDetailsPanel run={run} />}

      {hasChildren && !isCollapsed && (
        <ul role="list" className="divide-y divide-border border-t border-border">
          {children.map((child) => (
            <RunTreeRow
              key={child.run.run_id}
              node={child}
              collapsedIds={collapsedIds}
              expandedIds={expandedIds}
              onToggleCollapse={onToggleCollapse}
              onToggleExpand={onToggleExpand}
            />
          ))}
        </ul>
      )}
    </li>
  )
}
