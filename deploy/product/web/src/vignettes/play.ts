/**
 * Plays each looping scene while it is in view, and wires its pause button (WCAG 2.2.2), hidden in
 * the static HTML where it could not work. One button stops every scene: each then rests on its
 * finished state, as it does off screen (src/vignettes/scenes.css).
 */
export function playScenes() {
  const scenes = [...document.querySelectorAll<HTMLElement>("[data-scene]")];
  const buttons = [...document.querySelectorAll<HTMLButtonElement>("button[data-scene-toggle]")];
  const inView = new Set<Element>();
  let paused = false;
  const update = () => {
    for (const scene of scenes) scene.toggleAttribute("data-playing", !paused && inView.has(scene));
    for (const button of buttons) button.setAttribute("aria-pressed", String(paused));
  };
  const observer = new IntersectionObserver((entries) => {
    for (const { target, isIntersecting } of entries) {
      if (isIntersecting) inView.add(target);
      else inView.delete(target);
    }
    update();
  }, { threshold: 0.2 });
  for (const scene of scenes) observer.observe(scene);
  for (const button of buttons) {
    button.hidden = false;
    button.addEventListener("click", () => {
      paused = !paused;
      update();
    });
  }
}
