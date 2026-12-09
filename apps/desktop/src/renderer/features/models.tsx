import React, { useState } from "react";
import { Check, Copy } from "lucide-react";
import type { ModelKind, ModelSummary } from "../../shared/contracts";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "../components/ui/card";
import { Tabs, TabsList, TabsTrigger } from "../components/ui/tabs";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "../components/ui/table";
import { Badge } from "../components/ui/badge";
import { FieldError } from "../components/ui/field";
import { IconButton } from "../components/controls";
import { EmptyState } from "../components/detail";
import { useCopy } from "../hooks/use-copy";
import { errorMessage } from "../lib/error-message";
import { countOf, formatCompact } from "../lib/format";
import { hasContextWindow, MODEL_KINDS, modelPrice } from "../lib/models";
import { useShell } from "../lib/shell";
import { cn } from "../lib/utils";

// In a narrow table the id goes under the name and the kind and context
// columns go, so the price stays in view without scrolling sideways.
const WIDE_ONLY = "@max-[640px]/models:hidden";
const NARROW_ONLY = "hidden @max-[640px]/models:block";

export function ModelsPage(): React.JSX.Element {
  const { state } = useShell();
  const models = state.catalog?.models ?? [];
  const kinds = MODEL_KINDS.filter((kind) => models.some((model) => model.kind === kind.value));
  const [selected, setSelected] = useState<ModelKind | "all">("all");
  const filter = kinds.some((kind) => kind.value === selected) ? selected : "all";
  const shown = filter === "all" ? models : models.filter((model) => model.kind === filter);
  const { copy, error, isCopied, status } = useCopy();
  const verified = state.status === "verified";
  return (
    <div className="mx-auto min-h-full max-w-230 @container/models">
      <Card size="sm" role="region" aria-labelledby="models-title">
        <CardHeader>
          <CardTitle><h2 id="models-title">Catalog</h2></CardTitle>
          <CardDescription>{state.catalog ? `${countOf(models.length, "model", "models")} · ${verified ? "verified service" : "last verified catalog"}` : "Unavailable"}</CardDescription>
        </CardHeader>
        <CardContent>
          {/* Filters only when there is more than one kind to choose between; a narrow window scrolls them. */}
          {kinds.length > 1 && <Tabs className="mb-2" value={filter} onValueChange={(value) => setSelected(kinds.find((kind) => kind.value === value)?.value ?? "all")}>
            <div className="overflow-x-auto"><TabsList aria-label="Model kind" className="min-w-max">
              <TabsTrigger value="all">All</TabsTrigger>
              {kinds.map((kind) => <TabsTrigger key={kind.value} value={kind.value}><kind.icon className="@max-[640px]/models:hidden" aria-hidden />{kind.label}</TabsTrigger>)}
            </TabsList></div>
          </Tabs>}
          {shown.length === 0
            ? <EmptyState text="No verified catalog yet. Models appear here once protection verifies the service." />
            : <Table aria-label="Models">
              <TableHeader><TableRow>
                <TableHead><span className={NARROW_ONLY}>Name and id</span><span className={WIDE_ONLY}>Name</span></TableHead>
                <TableHead className={WIDE_ONLY}>Id</TableHead>
                <TableHead className={WIDE_ONLY}>Kind</TableHead>
                <TableHead className={cn("text-right", WIDE_ONLY)}>Context</TableHead>
                <TableHead className="text-right">Price</TableHead>
              </TableRow></TableHeader>
              <TableBody>{shown.map((model) => <ModelRow key={model.id} model={model} copied={isCopied(model.id)} onCopy={() => copy("Model id", model.id)} />)}</TableBody>
            </Table>}
          {error && <FieldError>Could not copy the model id. {errorMessage(error)}</FieldError>}
          {status}
        </CardContent>
      </Card>
    </div>
  );
}

function ModelRow({ model, copied, onCopy }: { model: ModelSummary; copied: boolean; onCopy(): void }): React.JSX.Element {
  // The service marks TEE models in the name; the badge says it once.
  const name = model.isTee ? model.name.replace(/ \[TEE\]$/, "") : model.name;
  const kind = MODEL_KINDS.find((entry) => entry.value === model.kind);
  const id = <span className="flex min-w-0 items-center gap-1">
    <code className="min-w-0 font-mono text-xs wrap-anywhere whitespace-normal text-muted-foreground select-text">{model.id}</code>
    <IconButton variant="ghost" size="icon-xs" label={`Copy ${model.id}`} onClick={onCopy}>{copied ? <Check /> : <Copy />}</IconButton>
  </span>;
  return <TableRow>
    <TableCell className="whitespace-normal">
      <span className="flex flex-wrap items-center gap-1.5 font-medium">{name}{model.isTee && <Badge variant="outline">TEE</Badge>}</span>
      <span className={cn(NARROW_ONLY, "mt-0.5")}>{id}</span>
    </TableCell>
    <TableCell className={cn("max-w-64", WIDE_ONLY)}>{id}</TableCell>
    <TableCell className={WIDE_ONLY}>{kind?.label ?? model.kind}</TableCell>
    <TableCell className={cn("text-right tabular-nums", WIDE_ONLY)}>{hasContextWindow(model) && model.contextLength ? formatCompact(model.contextLength) : "—"}</TableCell>
    <TableCell className="text-right whitespace-normal tabular-nums">{modelPrice(model) ?? "—"}</TableCell>
  </TableRow>;
}
