import { Menu, X } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { useHydrated } from "./islands.js";
import { ICON_BUTTON, ThemeToggle, type Theme } from "./theme.js";
import { LINKS, CONTAINER, ICON, Lockup } from "./siteParts.js";

/** The part of the site a page belongs to, which the header marks as current. */
export type Section = "security" | "compare" | "docs" | "reference";

export function isSection(value: string | undefined): value is Section {
  return value === "security" || value === "compare" || value === "docs" || value === "reference";
}

const NAV: { href: string; label: string; section?: Section }[] = [
  { href: "/#demo", label: "Demo" },
  { href: LINKS.security, label: "Security", section: "security" },
  { href: "/compare", label: "Compare", section: "compare" },
  { href: LINKS.docs, label: "Docs", section: "docs" },
  { href: LINKS.reference, label: "API reference", section: "reference" },
];

export function SiteHeader({ theme, onThemeChange, current }: { theme: Theme; onThemeChange: (theme: Theme) => void; current: Section | null }) {
  const [menuOpen, setMenuOpen] = useState(false);
  const menuId = useId();
  const hydrated = useHydrated();
  const header = useRef<HTMLElement>(null);
  const menuToggle = useRef<HTMLButtonElement>(null);

  // The open menu closes on Escape (returning focus to its button) and on a press outside the header.
  useEffect(() => {
    if (!menuOpen) return;
    const onPointerDown = (event: PointerEvent) => {
      if (event.target instanceof Node && header.current?.contains(event.target)) return;
      setMenuOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      setMenuOpen(false);
      menuToggle.current?.focus();
    };
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [menuOpen]);

  return (
    // The site's links beside the mark, the utilities and the one action at the other end.
    // Opaque, so no text reads through it. Focus moving out of the header (Tab past its last link)
    // closes the menu. A blur with no
    // relatedTarget is left to the pointerdown handler: Safari does not focus a link on a mouse
    // press, so closing here would hide the menu before the click on its link arrives.
    <header ref={header} onBlur={(event) => {
      if (event.relatedTarget instanceof Node && !event.currentTarget.contains(event.relatedTarget)) setMenuOpen(false);
    }} className="site-header sticky top-0 z-50 border-b bg-background">
      <div className={`${CONTAINER} flex h-18 items-center`}>
        <a href="/" className="flex" aria-label="Phala Pay home">
          <Lockup />
        </a>
        <nav aria-label="Site" className="ml-4 hidden self-stretch md:block lg:ml-8">
          <ul className="flex h-full items-center">
            {NAV.map(({ href, label, section }) => (
              <li key={label}>
                <a href={href} aria-current={section !== undefined && section === current ? "page" : undefined}
                  className="relative inline-flex h-9 items-center px-2.5 text-sm font-medium whitespace-nowrap text-muted-foreground transition-colors after:absolute after:inset-x-2.5 after:bottom-0.5 after:hidden after:h-px after:bg-foreground lg:px-3.5 lg:after:inset-x-3.5 hover:text-foreground aria-[current=page]:text-foreground aria-[current=page]:after:block">
                  {label}
                </a>
              </li>
            ))}
          </ul>
        </nav>
        <div className="ml-auto flex items-center gap-1">
          <a href={LINKS.repo} aria-label="GitHub" className={ICON_BUTTON}>
            <span aria-hidden="true" className="github-icon inline-block size-4 shrink-0 bg-current" />
          </a>
          <ThemeToggle theme={theme} onChange={onThemeChange} />
          <Button asChild size="sm" className="ml-2 hidden md:inline-flex">
            <a href={LINKS.selfHosting}>Self-host</a>
          </Button>
          {/* The menu works with script only; until the header hydrates, its place is kept, so the
              icons beside it do not move when it arrives. */}
          {hydrated ? (
            <button ref={menuToggle} type="button" className={`${ICON_BUTTON} md:hidden`} aria-label="Menu"
              aria-expanded={menuOpen} aria-controls={menuId} onClick={() => setMenuOpen((open) => !open)}>
              {menuOpen ? <X {...ICON} /> : <Menu {...ICON} />}
            </button>
          ) : <span aria-hidden="true" className="size-9 shrink-0 md:hidden" />}
        </div>
      </div>
      {hydrated && (
        <div id={menuId} hidden={!menuOpen} className="absolute inset-x-0 top-full border-b bg-background md:hidden">
          <nav aria-label="Menu" className={CONTAINER}>
            <ul className="divide-y">
              {[...NAV, { href: LINKS.selfHosting, label: "Self-host", section: undefined }].map(({ href, label, section }) => (
                <li key={label}>
                  <a href={href} aria-current={section !== undefined && section === current ? "page" : undefined}
                    className="flex h-12 items-center text-base font-medium aria-[current=page]:underline aria-[current=page]:decoration-2 aria-[current=page]:underline-offset-8" onClick={() => setMenuOpen(false)}>
                    {label}
                  </a>
                </li>
              ))}
            </ul>
          </nav>
        </div>
      )}
    </header>
  );
}
