import { useMemo, type ReactNode } from "react";
import { rowPaginationFeature, tableFeatures, useTable, type ColumnDef } from "@tanstack/react-table";
import type { RequestActivity } from "../../shared/contracts";
import { agentName, formatAudioDuration, hasMediaUsage, outcomeOf, usageParts, usageTokens } from "../lib/usage-presentation";
import { StateLabel } from "./state-label";
import { EmptyState } from "./detail";
import { formatDay, formatMoney, formatTimestamp } from "../lib/format";
import { Button } from "./ui/button";
import { Hint, HoverDetails } from "./hint";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "./ui/table";
import { cn } from "../lib/utils";

const features = tableFeatures({ rowPaginationFeature });
// In a narrow table the model goes under the agent, as in Overview's usage
// rows, so cost and result stay in view without scrolling sideways.
const MODEL_COLUMN = "@max-[760px]/usage-table:hidden";
const MERGED_ONLY = "hidden @max-[760px]/usage-table:block";
/** Cells with their own controls; a click in one, or in a popover it opens, is not a click on the row. */
const CONTROL_COLUMNS = new Set(["agent", "usage"]);

/** Tokens, or the images or audio a media request billed, with every count on hover. */
function UsageDetails({ item }: { item: RequestActivity }) {
  const parts = usageParts(item);
  const counts: [string, string | undefined][] = [];
  if (item.imageCount) counts.push(["Images", item.imageCount.toLocaleString()]);
  if (item.audioSeconds) counts.push(["Audio", formatAudioDuration(item.audioSeconds)]);
  if (item.speechCharacters) counts.push(["Characters", item.speechCharacters.toLocaleString()]);
  // A media request's zero token counts are left out, as on the RedPill web.
  if (!hasMediaUsage(item) || usageTokens(item)) {
    counts.push(["Input", item.inputTokens?.toLocaleString()], ["Output", item.outputTokens?.toLocaleString()],
      ["Cache read", item.cacheReadTokens?.toLocaleString()], ["Cache write", item.cacheWriteTokens?.toLocaleString()]);
  }
  return <HoverDetails value={<span className="grid justify-items-end tabular-nums">{parts.length ? parts.map((part) => <span key={part.unit}>{part.value} <span className="text-muted-foreground">{part.unit}</span></span>) : "—"}</span>}>
    <dl className="grid grid-cols-[1fr_auto] gap-x-4 gap-y-2 tabular-nums">
      {counts.map(([label, count]) => <div key={label} className="contents"><dt>{label}</dt><dd className="text-right">{count ?? "—"}</dd></div>)}
    </dl>
  </HoverDetails>;
}

export function UsageTable({ items, loading, pageIndex, pageSize, total, empty, onInspect }: {
  items: RequestActivity[]; loading: boolean; pageIndex: number; pageSize: number; total: number; empty: ReactNode; onInspect(item: RequestActivity): void;
}) {
  const columns = useMemo<ColumnDef<typeof features, RequestActivity>[]>(() => [
    { id: "time", header: "Time", cell: ({ row }) => {
      const date = new Date(row.original.at * 1000);
      return <time dateTime={date.toISOString()} className="block tabular-nums"><span className="block">{formatTimestamp(date.getTime())}</span><span className="block text-xs text-muted-foreground">{formatDay(date.getTime())}</span></time>;
    } },
    { id: "agent", header: () => <><span className={cn(MERGED_ONLY, "whitespace-normal")}>Agent and model</span><span className={MODEL_COLUMN}>Agent</span></>, cell: ({ row }) => <div className="grid justify-items-start gap-0.5">
      <Button variant="ghost" className="h-auto p-0 text-left" onClick={() => onInspect(row.original)} aria-label={`${agentName(row.original.agent)}, ${outcomeOf(row.original).label}, ${row.original.model ?? row.original.path}. View receipt`}>{agentName(row.original.agent)}</Button>
      <span className={cn(MERGED_ONLY, "max-w-48 min-w-24 font-mono text-xs whitespace-normal text-muted-foreground wrap-anywhere")}>{row.original.model ?? row.original.path}</span>
    </div> },
    { accessorKey: "model", header: "Model", cell: ({ row }) => <Hint content={row.original.model ?? row.original.path}><span className="block max-w-48 truncate font-mono text-xs">{row.original.model ?? row.original.path}</span></Hint> },
    { id: "usage", header: "Usage", cell: ({ row }) => <UsageDetails item={row.original} /> },
    { accessorKey: "costUsd", header: "Cost", cell: ({ row }) => <span className="block text-right tabular-nums">{row.original.costUsd === undefined ? "—" : formatMoney(row.original.costUsd)}</span> },
    { id: "outcome", header: "Result", cell: ({ row }) => { const outcome = outcomeOf(row.original); return <StateLabel tone={outcome.tone} text={outcome.label} />; } },
  ], [onInspect]);
  const table = useTable({ features, data: items, columns, getRowId: (item) => item.id, manualPagination: true, rowCount: total, state: { pagination: { pageIndex, pageSize } } });
  // Without rows, the placeholder stands in for the table (GNOME placeholder pages).
  if (items.length === 0) return <div className="grid min-h-24 place-items-center" aria-busy={loading}>{loading ? <EmptyState text="Loading usage history…" /> : empty}</div>;
  return <div className="@container/usage-table"><Table aria-label="Usage history" aria-busy={loading}>
      <TableHeader>{table.getHeaderGroups().map((group) => <TableRow key={group.id}>{group.headers.map((header) => <TableHead key={header.id} className={cn((header.id === "costUsd" || header.id === "usage") && "text-right", header.id === "model" && MODEL_COLUMN)}><table.FlexRender header={header} /></TableHead>)}</TableRow>)}</TableHeader>
      <TableBody>
        {table.getRowModel().rows.map((row) => <TableRow key={row.id} onClick={() => onInspect(row.original)}>{row.getAllCells().map((cell) => <TableCell key={cell.id} className={cn(cell.column.id === "usage" && "text-right", cell.column.id === "model" && MODEL_COLUMN)}
          onClick={CONTROL_COLUMNS.has(cell.column.id) ? (event) => event.stopPropagation() : undefined}><table.FlexRender cell={cell} /></TableCell>)}</TableRow>)}
      </TableBody>
    </Table></div>;
}
