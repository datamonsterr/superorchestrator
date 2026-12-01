import { useCallback, useEffect, useMemo, useState } from 'react'
import { FolderTree } from 'lucide-react'
import { useRunsTree } from '@/api/queries'
import { EmptyState } from '@/components/common/EmptyState'
import { ErrorAlert } from '@/components/common/ErrorAlert'
import { PageHeader } from '@/components/layout/PageHeader'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { FolderSection } from './FolderSection'
import { buildFolders, type RunTreeNode } from './model'

function filterActiveNodes(nodes: RunTreeNode[]): RunTreeNode[] {
  const out: RunTreeNode[] = []
  for (const node of nodes) {
    if (node.subtreeActiveCount === 0) continue
    out.push({
      ...node,
      children: filterActiveNodes(node.children),
    })
  }
  return out
}

export function RunsTreePage() {
  const query = useRunsTree()
  const [activeOnly, setActiveOnly] = useState(false)
  const [folderQuery, setFolderQuery] = useState('')
  const [collapsedIds, setCollapsedIds] = useState<Set<string>>(() => new Set())
  const [expandedIds, setExpandedIds] = useState<Set<string>>(() => new Set())
  const [now, setNow] = useState(() => Date.now())

  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), 60_000)
    return () => clearInterval(id)
  }, [])

  const toggleCollapse = useCallback((runId: string) => {
    setCollapsedIds((prev) => {
      const next = new Set(prev)
      if (next.has(runId)) next.delete(runId)
      else next.add(runId)
      return next
    })
  }, [])

  const toggleExpand = useCallback((runId: string) => {
    setExpandedIds((prev) => {
      const next = new Set(prev)
      if (next.has(runId)) next.delete(runId)
      else next.add(runId)
      return next
    })
  }, [])

  const runs = useMemo(() => query.data?.items ?? [], [query.data?.items])

  const folders = useMemo(() => {
    const built = buildFolders(runs, now)
    const needle = folderQuery.trim().toLowerCase()
    return built
      .filter((folder) => {
        if (!needle) return true
        return folder.label.toLowerCase().includes(needle) || (folder.cwd?.toLowerCase().includes(needle) ?? false)
      })
      .map((folder) => (activeOnly ? { ...folder, roots: filterActiveNodes(folder.roots) } : folder))
      .filter((folder) => folder.roots.length > 0)
  }, [runs, now, folderQuery, activeOnly])

  const hasFilters = activeOnly || folderQuery.trim().length > 0

  return (
    <div className="min-w-0">
      <PageHeader title="Runs" description="Run trees grouped by workspace folder." />

      <div className="mb-4 flex flex-wrap items-center gap-3">
        <Input
          type="search"
          className="min-h-11 max-w-xs lg:min-h-9"
          placeholder="Filter folders…"
          aria-label="Filter by folder"
          value={folderQuery}
          onChange={(e) => setFolderQuery(e.target.value)}
        />
        <div className="flex min-h-11 items-center gap-2 lg:min-h-9">
          <Switch id="runs-active-only" checked={activeOnly} onCheckedChange={setActiveOnly} />
          <Label htmlFor="runs-active-only" className="cursor-pointer text-sm">
            Active only
          </Label>
        </div>
      </div>

      {query.isError && !query.data ? (
        <ErrorAlert error={query.error} title="Could not load runs" onRetry={() => void query.refetch()} />
      ) : query.isPending ? (
        <div className="space-y-4" role="status" aria-busy="true" aria-label="Loading runs">
          <Skeleton className="h-36 w-full rounded-lg" />
          <Skeleton className="h-36 w-full rounded-lg" />
        </div>
      ) : runs.length === 0 ? (
        <EmptyState
          icon={FolderTree}
          title="No runs yet"
          description="Start an orchestrator session to see runs grouped by folder."
        />
      ) : folders.length === 0 && hasFilters ? (
        <EmptyState
          icon={FolderTree}
          title="No matching runs"
          description="Try clearing the folder filter or showing finished runs."
          action={
            <Button
              type="button"
              variant="outline"
              onClick={() => {
                setActiveOnly(false)
                setFolderQuery('')
              }}
            >
              Clear filters
            </Button>
          }
        />
      ) : (
        <div className="space-y-4">
          {query.isError && <ErrorAlert error={query.error} title="Showing stale data" onRetry={() => void query.refetch()} />}
          {folders.map((folder) => (
            <FolderSection
              key={folder.cwd ?? '__none__'}
              folder={folder}
              collapsedIds={collapsedIds}
              expandedIds={expandedIds}
              onToggleCollapse={toggleCollapse}
              onToggleExpand={toggleExpand}
            />
          ))}
        </div>
      )}
    </div>
  )
}
