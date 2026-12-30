import * as React from "react"
import { cn } from "@/lib/utils"

/**
 * A surface on the page: a 1px border, no shadow. Inside it, parts are set apart by dividers,
 * tables, and lists, never by another card.
 */
function Card({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="card"
      className={cn(
        "flex min-w-0 flex-col border border-border-strong bg-card text-card-foreground",
        className
      )}
      {...props}
    />
  )
}

/**
 * A card's inset from its edges, every cell's (src/siteParts.tsx, CELL): 20px on a phone, 24px from
 * sm. A part of a card outside its header and content takes it too.
 */
export const CARD_INSET = "px-5 sm:px-6"

/** The card's title row, its action (if any) on the right; a divider below it. */
function CardHeader({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="card-header"
      className={cn(
        "flex flex-wrap items-start justify-between gap-x-4 gap-y-2 border-b py-5",
        CARD_INSET,
        className
      )}
      {...props}
    />
  )
}

function CardTitle({ className, ...props }: React.ComponentProps<"h3">) {
  return (
    <h3
      data-slot="card-title"
      className={cn("text-heading font-medium", className)}
      {...props}
    />
  )
}

function CardDescription({ className, ...props }: React.ComponentProps<"p">) {
  return (
    <p
      data-slot="card-description"
      className={cn("text-sm text-muted-foreground", className)}
      {...props}
    />
  )
}

function CardContent({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="card-content"
      className={cn("py-6", CARD_INSET, className)}
      {...props}
    />
  )
}

export { Card, CardHeader, CardTitle, CardDescription, CardContent }
