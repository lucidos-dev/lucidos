import type { SkillInvocation } from './promptToggleMode';

export interface SlashFilter {
  query: string;
  args: string;
  nameEnded: boolean;
}

export type CommandItemKind = 'command' | 'skill';

export function parseSlashFilter(filter: string): SlashFilter {
  const text = filter.trimStart();
  const space = text.search(/\s/);
  if (space < 0) return { query: text.toLowerCase(), args: '', nameEnded: false };
  return { query: text.slice(0, space).toLowerCase(), args: text.slice(space).trim(), nameEnded: true };
}

export function filterSlashCommands(commands: string[], filter: string): string[] {
  const { query, nameEnded } = parseSlashFilter(filter);
  if (!query) return commands;
  return commands.filter((name) => {
    const lower = name.toLowerCase();
    return nameEnded ? lower === query : lower.includes(query);
  });
}

export function slashCommandText(
  name: string,
  filter: string,
  kind: CommandItemKind = 'command',
  invocation: SkillInvocation = 'slash',
): string {
  const { args } = parseSlashFilter(filter);
  const prefix = kind === 'skill' && invocation === 'skill-prefix' ? '/skill:' : '/';
  return args ? `${prefix}${name} ${args}` : `${prefix}${name}`;
}
