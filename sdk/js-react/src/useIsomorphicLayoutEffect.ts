import { useEffect, useLayoutEffect } from "react";

/** `useLayoutEffect`, but `useEffect` on a server, where React 18 warns about a layout effect. */
export const useIsomorphicLayoutEffect = typeof window === "undefined" ? useEffect : useLayoutEffect;
