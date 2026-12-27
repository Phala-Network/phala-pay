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
        "flex min-w-0 flex-col rounded-lg border bg-card text-card-foreground",
        className
      )}
      {...props}
    />
  )
}

/**
 * A card's inset from its edges, the same for every card on the site (the demo's panels, the
 * features in src/home/Features.tsx): 28px on a phone (20px under 384px, where the demo's controls need the
 * room), 40px from sm, 48px from 2xl. A part of a card outside its header, content, and footer takes
 * it too.
 */
export const CARD_INSET = "px-5 min-[24rem]:px-7 sm:px-10 2xl:px-12"

/** The card's title row, its action (if any) on the right; a divider below it. */
function CardHeader({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="card-header"
      className={cn(
        "flex flex-wrap items-start justify-between gap-x-4 gap-y-2 border-b py-6",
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
      className={cn("text-base font-semibold", className)}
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
      className={cn("py-8", CARD_INSET, className)}
      {...props}
    />
  )
}

/** The card's last part, under a divider. */
function CardFooter({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="card-footer"
      className={cn("border-t py-6", CARD_INSET, className)}
      {...props}
    />
  )
}

export { Card, CardHeader, CardTitle, CardDescription, CardContent, CardFooter }
