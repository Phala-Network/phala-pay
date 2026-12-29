import { ChevronRight } from "lucide-react";
import type { ReactNode } from "react";
import type { Field, OperationModel, ReferenceModel, TypeNode } from "../scripts/reference.ts";
import { CodeBody, CodeWindow, HighlightedLines } from "@/components/code";
import { cn } from "@/lib/utils";
import { Eyebrow, PAGE_LEAD_GAP } from "./siteParts.js";
import { divided } from "./text.js";
import { LONGEST_UNBROKEN_CODE } from "@/lib/typesetting";
import { DocsMobileNav, LABEL, NAV_LINK, NAV_COLUMN, NAV_SCROLL, PAGE_COLUMN, PROSE, SIDEBAR_LAYOUT } from "./DocsPage.js";

/**
 * An operation's or an object's two parts, across the page column: the fields in four ninths, the
 * example in five (a request's command, URL, and key each fit their line), their first lines on one
 * baseline; stacked below xl.
 */
const PART = "grid gap-y-10 xl:grid-cols-9 xl:items-baseline xl:gap-x-12 2xl:gap-x-16";

/**
 * A method as a small mono badge, tinted by its family: a read in the success tint, a write neutral,
 * a removal in the destructive tint. Its text stays in the foreground colour, so it keeps its
 * contrast whatever the tint.
 */
function Method({ method, className }: { method: string; className?: string }) {
  return (
    <span className={cn(
      "inline-flex h-5 min-w-12 shrink-0 items-center justify-center rounded-sm border px-1.5 font-mono text-xs font-semibold text-foreground uppercase",
      method === "get" ? "border-success/40 bg-success-muted" : method === "delete" ? "border-destructive/40 bg-destructive-muted" : "border-border-strong bg-muted",
      className,
    )}>
      {method}
    </span>
  );
}

/**
 * A schema's name, free to wrap where its words meet (`SubmitDepositAddress` / `TransactionRequest`
 * on a phone) and nowhere else.
 */
function SchemaName({ name }: { name: string }) {
  return name.split(/(?=[A-Z])/).map((part, index) => <span key={index}>{index > 0 && <wbr />}{part}</span>);
}

/** A type as the reference writes it: named objects link to their definition. */
function TypeLabel({ type }: { type: TypeNode }): ReactNode {
  switch (type.kind) {
    case "ref":
      return <a href={`#schema/${type.name}`} className="text-foreground underline decoration-foreground/30 underline-offset-2 hover:decoration-foreground"><SchemaName name={type.name} /></a>;
    case "array":
      return <>array of <TypeLabel type={type.items} /></>;
    case "map":
      return <>map of <TypeLabel type={type.values} /></>;
    case "union":
      return type.variants.map((variant, index) => <span key={index}>{index > 0 && " or "}<TypeLabel type={variant} /></span>);
    case "scalar":
      return (
        <>
          {type.values === undefined ? type.type : type.values.join(" | ")}
          {type.format !== undefined && <span className="text-muted-foreground"> ({type.format})</span>}
          {type.nullable && " or null"}
        </>
      );
  }
}

/** Fields: name, type, and whether required on one line, the description under them. */
function Fields({ fields, nested = false }: { fields: Field[]; nested?: boolean }) {
  return (
    <dl className={cn("divide-y border-y", nested && "mt-3 border-b-0 pl-4")}>
      {fields.map((field) => (
        <div key={field.name} className="py-4">
          <dt className="flex flex-wrap items-baseline gap-x-2 gap-y-1">
            {/* A name up to LONGEST_UNBROKEN_CODE characters on one line; a longer one breaks where it divides. */}
            <code className="min-w-0 font-mono text-mono font-semibold text-foreground">
              {field.name.length <= LONGEST_UNBROKEN_CODE ? <span className="whitespace-nowrap">{field.name}</span> : divided(field.name)}
            </code>
            <span className="font-mono text-xs text-muted-foreground"><TypeLabel type={field.type} /></span>
            {field.required && <span className="mono-label text-foreground">required</span>}
          </dt>
          <dd>
            {/* A field's description, a line or a few: balanced, as a caption. */}
            {field.html !== "" && <div className={cn(PROSE, "mt-1 text-sm [&_:is(p,li)]:text-balance")} dangerouslySetInnerHTML={{ __html: field.html }} />}
            {field.fields.length > 0 && (
              <details className="group mt-2">
                <summary className="inline-flex min-h-8 cursor-pointer items-center rounded-md border px-2.5 text-sm font-medium text-muted-foreground hover:text-foreground">
                  {field.fields.length} child field{field.fields.length === 1 ? "" : "s"}
                </summary>
                <Fields fields={field.fields} nested />
              </details>
            )}
          </dd>
        </div>
      ))}
    </dl>
  );
}

type Lines = Parameters<typeof HighlightedLines>[0]["lines"];

function Example({ title, label, lines }: { title: string; label: string; lines: Lines }) {
  return (
    <CodeWindow header={<span className="text-sm text-code-muted">{title}</span>}>
      <CodeBody label={label}>
        <HighlightedLines lines={lines} />
      </CodeBody>
    </CodeWindow>
  );
}

function OperationSection({ operation, examples }: { operation: OperationModel; examples: ReadonlyMap<string, Lines> }) {
  const success = operation.responses.find(({ status }) => status.startsWith("2"));
  const response = success?.type?.kind === "ref" ? examples.get(success.type.name) : undefined;
  return (
    <section id={operation.anchor} aria-labelledby={`${operation.anchor}-title`} className="scroll-mt-20 border-t py-14 2xl:py-16">
      <div data-layout="operation" className={PART}>
        <div data-column="left" className="min-w-0 xl:col-span-4">
          <h3 id={`${operation.anchor}-title`} className="text-heading font-semibold">{operation.summary}</h3>
          <p className="mt-2 flex flex-wrap items-center gap-2 font-mono text-mono">
            <Method method={operation.method} />
            <span className="min-w-0">{divided(operation.path)}</span>
          </p>
          {operation.html !== "" && <div className={cn(PROSE, "mt-5")} dangerouslySetInnerHTML={{ __html: operation.html }} />}
          {operation.parameters.map(({ in: place, fields }) => (
            <div key={place} className="mt-8">
              <h4 className="mb-2 text-sm font-semibold">{place === "path" ? "Path parameters" : place === "query" ? "Query parameters" : "Headers"}</h4>
              <Fields fields={fields} />
            </div>
          ))}
          {operation.body !== undefined && (
            <div className="mt-8">
              <h4 className="mb-2 text-sm font-semibold">Request body <span className="font-normal text-muted-foreground">· <TypeLabel type={operation.body.type} /></span></h4>
              <Fields fields={operation.body.fields} />
            </div>
          )}
          <div className="mt-8">
            <h4 className="mb-2 text-sm font-semibold">Responses</h4>
            <dl className="divide-y border-y">
              {operation.responses.map(({ status, html, type }) => (
                <div key={status} className="grid grid-cols-[3.5rem_minmax(0,1fr)] gap-3 py-3.5 text-sm">
                  <dt className={cn("font-mono font-semibold", status.startsWith("2") ? "text-success" : "text-foreground")}>{status}</dt>
                  <dd className="min-w-0">
                    <div className={cn(PROSE, "text-sm [&_p]:m-0")} dangerouslySetInnerHTML={{ __html: html }} />
                    {type !== undefined && status.startsWith("2") && (
                      <p className="mt-1 font-mono text-xs text-muted-foreground">Returns <TypeLabel type={type} /></p>
                    )}
                  </dd>
                </div>
              ))}
            </dl>
          </div>
        </div>
        {/* The request, and folded under it the object the response returns (its example, as under
            Objects). From xl the column stays in view beside a long operation, as Stripe's API
            reference keeps its examples. */}
        <div data-column="right" className="flex min-w-0 flex-col gap-3 xl:sticky xl:top-20 xl:col-span-5">
          <Example title="Request" label={`${operation.summary}: request`} lines={operation.request} />
          {success?.type !== undefined && (response === undefined ? (
            <p className="text-sm text-muted-foreground">
              Response {success.status}: <span className="font-mono text-xs"><TypeLabel type={success.type} /></span>
            </p>
          ) : (
            <details className="group">
              <summary className="inline-flex min-h-8 cursor-pointer items-center gap-1.5 rounded-md text-sm text-muted-foreground hover:text-foreground [&::-webkit-details-marker]:hidden">
                <ChevronRight aria-hidden="true" strokeWidth={1.75} className="size-4 group-open:rotate-90 motion-safe:transition-transform" />
                Response {success.status}: <span className="font-mono text-xs"><SchemaName name={success.type.kind === "ref" ? success.type.name : ""} /></span>
              </summary>
              <div className="mt-2">
                <Example title={`Response ${success.status}`} label={`${operation.summary}: response`} lines={response} />
              </div>
            </details>
          ))}
        </div>
      </div>
    </section>
  );
}

/** The reference's navigation: the introduction's sections, then each tag with its operations. */
function ReferenceNav({ model }: { model: ReferenceModel }) {
  return (
    <nav aria-label="API reference" data-scroll-spy className="text-sm">
      <p className={cn(LABEL, "pr-2 pb-1.5 pl-2.5")}>Introduction</p>
      <ul>
        {model.intro.map(({ id, title }) => (
          <li key={id}><a href={`#${id}`} className={NAV_LINK}>{title}</a></li>
        ))}
      </ul>
      {model.tags.map(({ name, title, anchor, operations }) => (
        <div key={name} className="mt-5">
          <a href={`#${anchor}`} className={cn(LABEL, "block pr-2 pb-1 pl-2.5 hover:text-foreground aria-[current=location]:text-foreground")}>{title}</a>
          <ul>
            {operations.map((operation) => (
              <li key={operation.id}>
                <a href={`#${operation.anchor}`} className={cn(NAV_LINK, "items-start gap-2.5 py-1.5")}>
                  <Method method={operation.method} />
                  <span className="min-w-0 text-balance">{operation.summary}</span>
                </a>
              </li>
            ))}
          </ul>
        </div>
      ))}
      <a href="#objects" className={cn(LABEL, "mt-5 block pr-2 pl-2.5 hover:text-foreground aria-[current=location]:text-foreground")}>Objects</a>
    </nav>
  );
}

export function ReferencePage({ model }: { model: ReferenceModel }) {
  const examples = new Map(model.schemas.flatMap(({ name, example }) => (example === undefined ? [] : [[name, example] as const])));
  return (
    <div data-layout="sidebar" className={SIDEBAR_LAYOUT}>
      {/* The one part of the site that scrolls on its own: the reference's navigation. */}
      <aside data-column="left" className={NAV_COLUMN}>
        <div className={NAV_SCROLL}>
          <ReferenceNav model={model} />
        </div>
      </aside>
      <main id="top" data-column="right" className={PAGE_COLUMN}>
        <DocsMobileNav label="API reference menu"><ReferenceNav model={model} /></DocsMobileNav>
        <Eyebrow>API reference · v{model.version}</Eyebrow>
        <h1 className="mt-4 text-title-sm font-semibold sm:text-title">{model.title}</h1>
        {/* The introduction to one width, the docs' (src/DocsPage.tsx); the operations below take the column's. */}
        <div className="max-w-3xl [--container-measure:none]">
          <div className={cn(PROSE, PAGE_LEAD_GAP, "text-lead")} dangerouslySetInnerHTML={{ __html: model.lead }} />
          <dl className="mt-8 grid gap-4 text-sm sm:grid-cols-2">
            {model.servers.map(({ url, description }) => (
              <div key={url} className="rounded-xl border bg-card px-6 py-5 shadow-card">
                <dt className="text-muted-foreground">{description}</dt>
                <dd className="mt-1 font-mono text-mono">{divided(url)}</dd>
              </div>
            ))}
          </dl>
          {model.intro.map(({ id, title, html }) => (
            <section key={id} id={id} aria-labelledby={`${id}-title`} className="scroll-mt-20 border-t py-12 first-of-type:mt-12">
              <h2 id={`${id}-title`} className="text-title-sm font-semibold">{title}</h2>
              <div className={cn(PROSE, "mt-5")} dangerouslySetInnerHTML={{ __html: html }} />
            </section>
          ))}
        </div>
        {model.tags.map(({ name, title, anchor, html, operations }) => (
          <section key={name} id={anchor} aria-labelledby={`${anchor}-title`} className="scroll-mt-20 pt-20">
            <h2 id={`${anchor}-title`} className="text-title-sm font-semibold">{title}<span className="sr-only"> operations</span></h2>
            {html !== "" && <div className={cn(PROSE, "mt-4 max-w-3xl [--container-measure:none]")} dangerouslySetInnerHTML={{ __html: html }} />}
            <div className="mt-8">
              {operations.map((operation) => <OperationSection key={operation.id} operation={operation} examples={examples} />)}
            </div>
          </section>
        ))}
        <section id="objects" aria-labelledby="objects-title" className="scroll-mt-20 pt-20">
          <h2 id="objects-title" className="text-title-sm font-semibold">Objects</h2>
          {model.schemas.map(({ name, anchor, html, fields, example }) => (
            <section key={name} id={anchor} aria-labelledby={`${anchor}-title`} className="scroll-mt-20 border-t py-12">
              <div data-layout="operation" className={PART}>
                <div data-column={example === undefined ? undefined : "left"} className={cn("min-w-0", example === undefined ? "xl:col-span-9" : "xl:col-span-4")}>
                  <h3 id={`${anchor}-title`} className="font-mono text-base font-semibold"><SchemaName name={name} /></h3>
                  {html !== "" && <div className={cn(PROSE, "mt-2")} dangerouslySetInnerHTML={{ __html: html }} />}
                  {fields.length > 0 && <div className="mt-4"><Fields fields={fields} /></div>}
                </div>
                {example !== undefined && <div data-column="right" className="min-w-0 xl:col-span-5"><Example title="Example" label={`${name} example`} lines={example} /></div>}
              </div>
            </section>
          ))}
        </section>
      </main>
    </div>
  );
}
