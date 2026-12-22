export function forceStyle(element: HTMLElement, declarations: Record<string, string>): () => void {
  const { style } = element;
  const prior = new Map<string, readonly [string, string]>();
  const held = new Map<string, string>();
  const isHeld = (name: string) => held.get(name) === style.getPropertyValue(name)
    && style.getPropertyPriority(name) === 'important';
  const force = () => {
    for (const [name, value] of Object.entries(declarations)) {
      if (isHeld(name)) continue;
      prior.set(name, [style.getPropertyValue(name), style.getPropertyPriority(name)]);
      style.setProperty(name, value, 'important');
      held.set(name, style.getPropertyValue(name));
    }
  };
  force();
  const observer = new MutationObserver(force);
  observer.observe(element, { attributes: true, attributeFilter: ['style'] });
  return () => {
    observer.disconnect();
    for (const [name, [value, priority]] of prior) {
      if (!isHeld(name)) continue;
      if (value) style.setProperty(name, value, priority);
      else style.removeProperty(name);
    }
  };
}
