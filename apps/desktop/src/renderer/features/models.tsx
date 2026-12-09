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
import { countOf, formatCompact, formatDate } from "../lib/format";
import { catalogLabel, formatUsd, hasContextWindow, MODEL_KINDS, modelLifecycle, modelMatches, modelPrice, modelPrices, PRICE_COLUMNS } from "../lib/models";
import { useShell } from "../lib/shell";
import { cn } from "../lib/utils";

// A narrow table merges the context and price columns into one price in the
// kind's unit, so it fits without scrolling sideways. More price columns need
// a wider container before the table splits them out.
const LAYOUTS = {
  few: { wide: "@max-[640px]/models:hidden", narrow: "hidden @max-[640px]/models:table-cell", model: "min-w-52 @max-[640px]/models:min-w-0" },
  many: { wide: "@max-[880px]/models:hidden", narrow: "hidden @max-[880px]/models:table-cell", model: "min-w-52 @max-[880px]/models:min-w-0" },
};
type Layout = (typeof LAYOUTS)[keyof typeof LAYOUTS];
const FIGURE = "px-2 text-right tabular-nums";

export function ModelsPage(): React.JSX.Element {
  const { state } = useShell();
  const models = state.catalog?.models ?? [];
  const kinds = MODEL_KINDS.filter((kind) => models.some((model) => model.kind === kind.value));
  const [selected, setSelected] = useState<ModelKind | "all">("all");
  const [search, setSearch] = useState("");
  const searchInput = useRef<HTMLInputElement>(null);
  const filter = kinds.some((kind) => kind.value === selected) ? selected : "all";
  const shown = models.filter((model) => (filter === "all" || model.kind === filter) && modelMatches(model, search));
  const priceColumns = PRICE_COLUMNS.filter((column) => !column.optional || shown.some((model) => column.price(model) !== undefined));
  const layout = priceColumns.length > 4 ? LAYOUTS.many : LAYOUTS.few;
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
              : <Table aria-label="Models">
                <TableHeader><TableRow>
                  <TableHead>Model</TableHead>
                  <TableHead className={cn(FIGURE, layout.wide)}>Context</TableHead>
                  {priceColumns.map((column) => <TableHead key={column.label} className={cn(FIGURE, layout.wide)}>{column.label}</TableHead>)}
                  <TableHead className={cn(FIGURE, layout.narrow)}>Price</TableHead>
                </TableRow></TableHeader>
                <TableBody>{shown.map((model) => <ModelRow key={model.id} model={model} layout={layout} priceColumns={priceColumns} copied={isCopied(model.id)} onCopy={() => copy("Model id", model.id)} onOpen={() => details.show(model)} />)}</TableBody>
              </Table>}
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

function ModelRow({ model, layout, priceColumns, copied, onCopy, onOpen }: { model: ModelSummary; layout: Layout; priceColumns: typeof PRICE_COLUMNS; copied: boolean; onCopy(): void; onOpen(): void }): React.JSX.Element {
  const name = displayName(model);
  const figure = (value: string | undefined) => value ?? <span className="text-muted-foreground">—</span>;
  // The model cell takes the width the figures leave, at least enough for a
  // name and its badges, and truncates its name and id in it.
  return <TableRow onClick={onOpen}>
    <TableCell className={cn("w-full max-w-0", layout.model)}>
      <div className="flex min-w-0 items-center gap-1.5">
        <Hint content={name}>
          <Button variant="ghost" className="block h-auto min-w-0 shrink truncate p-0 text-left hover:bg-transparent" aria-haspopup="dialog" aria-label={`${name}. View details`} onClick={(event) => { stopRowClick(event); onOpen(); }}>{name}</Button>
        </Hint>
        <span className="flex shrink-0 items-center gap-1.5">
          {model.isTee && <Badge variant="outline">TEE</Badge>}
          <LifecycleBadge model={model} />
        </span>
      </div>
      <div className="mt-0.5 flex min-w-0 items-center gap-1">
        <code className="min-w-0 truncate font-mono text-xs text-muted-foreground select-text">{model.id}</code>
        <IconButton variant="ghost" size="icon-xs" label={`Copy ${model.id}`} onClick={(event) => { stopRowClick(event); onCopy(); }}>{copied ? <Check /> : <Copy />}</IconButton>
      </div>
    </TableCell>
    <TableCell className={cn(FIGURE, layout.wide)}>{figure(hasContextWindow(model) && model.contextLength ? formatCompact(model.contextLength) : undefined)}</TableCell>
    {priceColumns.map((column) => {
      const price = column.price(model);
      return <TableCell key={column.label} className={cn(FIGURE, layout.wide)}>{figure(price === undefined ? undefined : formatUsd(price))}</TableCell>;
    })}
    <TableCell className={cn(FIGURE, layout.narrow, "min-w-32 whitespace-normal")}>{figure(modelPrice(model))}</TableCell>
  </TableRow>;
}

/** The RedPill web's Deprecated and Deprecating badges; a deprecating model's hint gives the date. */
function LifecycleBadge({ model }: { model: ModelSummary }): React.JSX.Element | null {
  const lifecycle = modelLifecycle(model);
  if (!lifecycle) return null;
  if (lifecycle.status === "deprecated") return <StateLabel tone="danger" text="Deprecated" />;
  const date = formatDate(lifecycle.date);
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
    <AppDialog {...control} title={displayName(model)} description={[kind?.label ?? model.kind, model.isTee && "TEE"].filter(Boolean).join(" · ")} className="sm:max-w-xl">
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
            <EvidenceValue>{lifecycle.status === "deprecated" ? "Deprecated" : "Will be deprecated"} on {formatDate(lifecycle.date)}</EvidenceValue>
          </>}
          {model.inputModalities.length > 0 && <><EvidenceTerm>Inputs</EvidenceTerm><EvidenceValue>{labels(model.inputModalities)}</EvidenceValue></>}
          {model.outputModalities.length > 0 && <><EvidenceTerm>Outputs</EvidenceTerm><EvidenceValue>{labels(model.outputModalities)}</EvidenceValue></>}
          {hasContextWindow(model) && model.contextLength ? <><EvidenceTerm>Context</EvidenceTerm><EvidenceValue>{tokens(model.contextLength)}</EvidenceValue></> : null}
          {hasContextWindow(model) && model.maxOutputLength ? <><EvidenceTerm>Max output</EvidenceTerm><EvidenceValue>{tokens(model.maxOutputLength)}</EvidenceValue></> : null}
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
