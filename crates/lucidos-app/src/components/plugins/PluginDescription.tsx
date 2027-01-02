import { Fragment, type ComponentChildren } from 'preact';
import { SkText } from '../shared/Skeleton';

export function splitPluginDescription(description: string): string[] {
  return description.replace(/\r\n/g, '\n').split(/\n[^\S\n]*\n/)
    .map((part) => part.trim().replace(/[^\S\n]*\n[^\S\n]*/g, ' '))
    .filter(Boolean);
}

export function PluginDescription({ description = '', class: cls, w, lead }: {
  description?: string;
  class: string;
  w: string;
  lead?: ComponentChildren;
}) {
  return (
    <SkText class={cls} as="div" w={w}>
      {splitPluginDescription(description).map((paragraph, i) => (
        <Fragment key={i}>{i > 0 && '\n'}<p>{i === 0 && lead}{paragraph}</p></Fragment>
      ))}
    </SkText>
  );
}
