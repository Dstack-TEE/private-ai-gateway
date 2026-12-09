import React, { useRef, useState } from "react";
import { Check, Copy, Search } from "lucide-react";
import type { ModelKind, ModelSummary } from "../../shared/contracts";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "../components/ui/card";
import { Tabs, TabsList, TabsTrigger } from "../components/ui/tabs";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "../components/ui/table";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { FieldError } from "../components/ui/field";
import { InputGroup, InputGroupAddon, InputGroupInput } from "../components/ui/input-group";
import { IconButton } from "../components/controls";
import { EmptyState, EvidenceTerm, EvidenceValue } from "../components/detail";
import { AppDialog, AppDialogBody, DoneFooter, useDialog, type DialogControl } from "../components/app-dialog";
import { StateLabel, StatusDot } from "../components/state-label";
import { Hint } from "../components/hint";
import { useCopy } from "../hooks/use-copy";
import { errorMessage } from "../lib/error-message";
import { countOf, formatCalendarDate } from "../lib/format";
import { catalogLabel, hasContextWindow, hasOutputTokens, MODEL_KINDS, modelColumns, modelLifecycle, modelMatches, modelPrices, type ModelColumn } from "../lib/models";
import { useShell } from "../lib/shell";
import { cn } from "../lib/utils";

const FIGURE = "px-2 text-right tabular-nums";
// A narrow table keeps the model and its price columns, without scrolling sideways.
const SECONDARY = "@max-[640px]/models:hidden";

export function ModelsPage(): React.JSX.Element {
  const { state } = useShell();
  const models = state.catalog?.models ?? [];
  const kinds = MODEL_KINDS.filter((kind) => models.some((model) => model.kind === kind.value));
  const [selected, setSelected] = useState<ModelKind | "all">("all");
  const [search, setSearch] = useState("");
  const searchInput = useRef<HTMLInputElement>(null);
  const filter = kinds.some((kind) => kind.value === selected) ? selected : "all";
  const shown = models.filter((model) => (filter === "all" || model.kind === filter) && modelMatches(model, search));
  // One table per kind, in the tabs' order, so a column's prices share a unit.
  const sections = kinds.flatMap((kind) => {
    const listed = shown.filter((model) => model.kind === kind.value);
    return listed.length ? [{ kind, models: listed }] : [];
  });
  const { copy, error, isCopied, status } = useCopy();
  const details = useDialog<ModelSummary>();
  const verified = state.status === "verified";
  return (
    <div className="mx-auto min-h-full max-w-230 @container/models">
      <Card size="sm" role="region" aria-labelledby="models-title">
        <CardHeader>
          <CardTitle><h2 id="models-title">Catalog</h2></CardTitle>
          <CardDescription>{state.catalog ? `${countOf(models.length, "model", "models")} · ${verified ? "verified service" : "last verified catalog"}` : "Unavailable"}</CardDescription>
        </CardHeader>
        <CardContent>
          {models.length > 0 && <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
            {/* Filters only when there is more than one kind to choose between; a narrow window scrolls them. */}
            {kinds.length > 1 && <Tabs className="min-w-0 max-w-full" value={filter} onValueChange={(value) => setSelected(kinds.find((kind) => kind.value === value)?.value ?? "all")}>
              <div className="overflow-x-auto"><TabsList aria-label="Model kind" className="min-w-max">
                <TabsTrigger value="all">All</TabsTrigger>
                {kinds.map((kind) => <TabsTrigger key={kind.value} value={kind.value}><kind.icon className="@max-[640px]/models:hidden" aria-hidden />{kind.label}</TabsTrigger>)}
              </TabsList></div>
            </Tabs>}
            <InputGroup className="w-60 @max-[640px]/models:w-full">
              <InputGroupAddon><Search aria-hidden /></InputGroupAddon>
              <InputGroupInput ref={searchInput} type="search" aria-label="Search models" placeholder="Search by name or id" autoComplete="off" spellCheck={false} value={search} onChange={(event) => setSearch(event.target.value)} />
            </InputGroup>
          </div>}
          {models.length === 0
            ? <EmptyState text="No verified catalog yet. Models appear here once protection verifies the service." />
            : shown.length === 0
              ? <EmptyState text="No models match this search." action={<Button variant="outline" size="sm" onClick={() => { searchInput.current?.focus(); setSearch(""); }}>Clear Search</Button>} />
              // With headings, the first sits as far below the filters as sections are apart.
              : <div className={cn("grid gap-5", filter === "all" && "mt-5")}>{sections.map(({ kind, models: listed }) => {
                const columns = modelColumns(kind.value, listed);
                const headingId = `models-${kind.value}`;
                return <section key={kind.value} aria-labelledby={filter === "all" ? headingId : undefined}>
                  {filter === "all" && <h3 id={headingId} className="flex items-center gap-1.5 px-3 text-sm font-semibold"><kind.icon className="size-4 text-muted-foreground" aria-hidden />{kind.label}<span className="font-normal text-muted-foreground">{listed.length.toLocaleString()}</span></h3>}
                  <Table aria-label={`${kind.label} models`}>
                    <TableHeader><TableRow>
                      <TableHead>Model</TableHead>
                      {columns.map((column) => <TableHead key={column.label} className={cn(FIGURE, column.secondary && SECONDARY)}>{column.label}</TableHead>)}
                    </TableRow></TableHeader>
                    <TableBody>{listed.map((model) => <ModelRow key={model.id} model={model} columns={columns} copied={isCopied(model.id)} onCopy={() => copy("Model id", model.id)} onOpen={() => details.show(model)} />)}</TableBody>
                  </Table>
                </section>;
              })}</div>}
          {error && <FieldError>Could not copy the model id. {errorMessage(error)}</FieldError>}
          {status}
        </CardContent>
      </Card>
      {details.payload && <ModelDialog key={details.key} model={details.payload} {...details.control} />}
    </div>
  );
}

/** The service marks TEE models in the name; the TEE badge says it once. */
function displayName(model: ModelSummary): string {
  return model.isTee ? model.name.replace(/ \[TEE\]$/, "") : model.name;
}

// Controls inside a clickable row act alone, without also opening the details.
const stopRowClick = (event: React.MouseEvent) => event.stopPropagation();

function ModelRow({ model, columns, copied, onCopy, onOpen }: { model: ModelSummary; columns: ModelColumn[]; copied: boolean; onCopy(): void; onOpen(): void }): React.JSX.Element {
  const name = displayName(model);
  // The model cell takes the width the figures leave. The name wraps to two
  // lines and the badges below it, rather than shrinking it to a few letters.
  return <TableRow onClick={onOpen}>
    <TableCell className="w-full max-w-0 min-w-32">
      <div className="flex flex-wrap items-center gap-x-1.5 gap-y-1">
        <Hint content={name}>
          <Button variant="ghost" className="h-auto min-w-0 shrink justify-start p-0 text-left whitespace-normal hover:bg-transparent" aria-haspopup="dialog" aria-label={`${name}. View details`} onClick={(event) => { stopRowClick(event); onOpen(); }}><span className="line-clamp-2">{name}</span></Button>
        </Hint>
        {(model.isTee || model.uncensored || model.deprecationDate) && <span className="flex shrink-0 items-center gap-1.5">
          {model.isTee && <Badge variant="outline">TEE</Badge>}
          {model.uncensored && <Badge variant="outline">Uncensored</Badge>}
          <LifecycleBadge model={model} />
        </span>}
      </div>
      <div className="mt-0.5 flex min-w-0 items-center gap-1">
        <code className="min-w-0 truncate font-mono text-xs text-muted-foreground select-text">{model.id}</code>
        <IconButton variant="ghost" size="icon-xs" label={`Copy ${model.id}`} onClick={(event) => { stopRowClick(event); onCopy(); }}>{copied ? <Check /> : <Copy />}</IconButton>
      </div>
    </TableCell>
    {columns.map((column) => <TableCell key={column.label} className={cn(FIGURE, column.secondary && SECONDARY)}>{column.value(model) ?? <span className="text-muted-foreground">—</span>}</TableCell>)}
  </TableRow>;
}

/** The RedPill web's Deprecated and Deprecating badges; a deprecating model's hint gives the date. */
function LifecycleBadge({ model }: { model: ModelSummary }): React.JSX.Element | null {
  const lifecycle = modelLifecycle(model);
  if (!lifecycle) return null;
  if (lifecycle.status === "deprecated") return <StateLabel tone="danger" text="Deprecated" />;
  const date = formatCalendarDate(lifecycle.date);
  return <Hint content={`Will be deprecated on ${date}`}>
    <Badge variant="outline" render={<button type="button" onClick={stopRowClick} />} className="text-muted-foreground">
      <StatusDot tone="warning" />Deprecating<span className="sr-only"> on {date}</span>
    </Badge>
  </Hint>;
}

function ModelDialog({ model, ...control }: { model: ModelSummary } & DialogControl): React.JSX.Element {
  const { copy, error, isCopied, status } = useCopy();
  const kind = MODEL_KINDS.find((entry) => entry.value === model.kind);
  const lifecycle = modelLifecycle(model);
  const prices = modelPrices(model);
  const tokens = (count: number) => `${count.toLocaleString()} tokens`;
  const labels = (values: string[]) => values.map(catalogLabel).join(", ");
  return (
    <AppDialog {...control} title={displayName(model)} description={[kind?.label ?? model.kind, model.isTee && "TEE", model.uncensored && "Uncensored"].filter(Boolean).join(" · ")} className="sm:max-w-xl">
      <AppDialogBody className="flex flex-col gap-5" label="Model details">
        {model.description && <p className="text-sm whitespace-pre-line text-muted-foreground select-text">{model.description}</p>}
        <dl className="grid grid-cols-[96px_minmax(0,1fr)] gap-x-4 gap-y-4.5 text-sm max-[440px]:grid-cols-1">
          <EvidenceTerm>Id</EvidenceTerm>
          <EvidenceValue className="flex items-center gap-1">
            <code className="min-w-0 font-mono text-xs">{model.id}</code>
            <IconButton variant="ghost" size="icon-xs" label="Copy model id" onClick={() => copy("Model id", model.id)}>{isCopied(model.id) ? <Check /> : <Copy />}</IconButton>
          </EvidenceValue>
          {lifecycle && <>
            <EvidenceTerm>Deprecation</EvidenceTerm>
            <EvidenceValue>{lifecycle.status === "deprecated" ? "Deprecated" : "Will be deprecated"} on {formatCalendarDate(lifecycle.date)}</EvidenceValue>
          </>}
          {model.inputModalities.length > 0 && <><EvidenceTerm>Inputs</EvidenceTerm><EvidenceValue>{labels(model.inputModalities)}</EvidenceValue></>}
          {model.outputModalities.length > 0 && <><EvidenceTerm>Outputs</EvidenceTerm><EvidenceValue>{labels(model.outputModalities)}</EvidenceValue></>}
          {hasContextWindow(model) && model.contextLength ? <><EvidenceTerm>Context</EvidenceTerm><EvidenceValue>{tokens(model.contextLength)}</EvidenceValue></> : null}
          {hasOutputTokens(model) && model.maxOutputLength ? <><EvidenceTerm>Max output</EvidenceTerm><EvidenceValue>{tokens(model.maxOutputLength)}</EvidenceValue></> : null}
          {model.capabilities.length > 0 && <><EvidenceTerm>Capabilities</EvidenceTerm><EvidenceValue>{labels(model.capabilities)}</EvidenceValue></>}
          <EvidenceTerm>Price</EvidenceTerm>
          <EvidenceValue>
            {prices.length === 0 ? "Not listed" : <dl className="grid grid-cols-[1fr_auto] gap-x-4 gap-y-2 tabular-nums">
              {prices.map(({ label, value }) => <React.Fragment key={label}><EvidenceTerm>{label}</EvidenceTerm><EvidenceValue className="text-right">{value}</EvidenceValue></React.Fragment>)}
            </dl>}
          </EvidenceValue>
        </dl>
        {error && <FieldError>Could not copy the model id. {errorMessage(error)}</FieldError>}
        {status}
      </AppDialogBody>
      <DoneFooter />
    </AppDialog>
  );
}
