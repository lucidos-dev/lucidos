import type { ComponentChildren } from 'preact';
import { useLayoutEffect, useRef, useState } from 'preact/hooks';
import { createDisclosureRoll } from '@lucidos/disclosure-roll';
import { durationScale, isReducedMotion } from '../../utils/motion';

export function Disclosure({ open, instant = false, appear = false, onClosed, children, class: className, bodyClass }: {
  open: boolean;
  instant?: boolean;
  appear?: boolean;
  onClosed?: () => void;
  children: ComponentChildren;
  class?: string;
  bodyClass?: string;
}) {
  const outer = useRef<HTMLDivElement>(null);
  const body = useRef<HTMLDivElement>(null);
  const shown = useRef(appear ? false : open);
  const onClosedRef = useRef(onClosed);
  onClosedRef.current = onClosed;
  const [roll] = useState(() => createDisclosureRoll({ durationScale: () => durationScale.value, isReducedMotion }));
  const lastOpenChildren = useRef(children);
  if (open) lastOpenChildren.current = children;
  const [leaving, setLeaving] = useState(false);
  const [rolling, setRolling] = useState(false);

  const closingNow = shown.current && !open && roll.canAnimate(instant);
  const present = open || leaving || closingNow;

  useLayoutEffect(() => roll.cancel, [roll]);
  useLayoutEffect(() => {
    if (shown.current === open) return;
    shown.current = open;
    const onSettled = () => {
      setLeaving(false);
      if (!open) onClosedRef.current?.();
    };
    const box = outer.current;
    const content = body.current;
    if (!box || !content) {
      roll.cancel();
      setRolling(false);
      onSettled();
      return;
    }
    setLeaving(!open && roll.canAnimate(instant));
    roll.transition(box, content, { open, instant, onRolling: setRolling, onSettled });
  }, [open]);

  if (!present) return null;
  const outerClass = ['disclosure', rolling && 'is-rolling', className].filter(Boolean).join(' ');
  const innerClass = ['disclosure-body', bodyClass].filter(Boolean).join(' ');
  return (
    <div ref={outer} class={outerClass}>
      <div ref={body} class={innerClass} inert={!open}>
        {lastOpenChildren.current}
      </div>
    </div>
  );
}
