/** Chromium exposes this state on Document while prerendering a speculation target. */
export function isPrerendering(): boolean {
  return Reflect.get(document, "prerendering") === true;
}
