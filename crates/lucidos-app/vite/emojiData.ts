import type { Plugin } from 'vite';

type EmojiRow = [emoji: string, name: string, shortcodes: string[], keywords: string[], group: number];

const bare = (emoji: string) => emoji.replaceAll('\ufe0f', '');

async function emojiTable(): Promise<{ groups: string[]; rows: EmojiRow[] }> {
  const [{ default: unicode }, { gemoji }, { default: emojilib }] = await Promise.all([
    import('unicode-emoji-json/data-by-emoji.json', { with: { type: 'json' } }),
    import('gemoji'),
    import('emojilib', { with: { type: 'json' } }),
  ]);
  const coded = new Map(gemoji.map(entry => [bare(entry.emoji), entry]));
  const worded = new Map(Object.entries(emojilib as Record<string, string[]>).map(([emoji, words]) => [bare(emoji), words]));
  const groups = [...new Set(Object.values(unicode).map(entry => entry.group))];
  const rows = Object.entries(unicode).map(([emoji, { name, group }]): EmojiRow => {
    const code = coded.get(bare(emoji));
    const keywords = [...new Set([...(code?.tags ?? []), ...(worded.get(bare(emoji)) ?? [])])];
    return [emoji, name, code?.names ?? [], keywords, groups.indexOf(group)];
  });
  return { groups, rows };
}

export function emojiDataModule(): Plugin {
  const moduleId = 'virtual:emoji-data';
  const resolvedId = '\0' + moduleId;
  return {
    name: 'lucidos-emoji-data',
    resolveId(id) {
      if (id === moduleId) return resolvedId;
    },
    async load(id) {
      if (id !== resolvedId) return;
      const { groups, rows } = await emojiTable();
      return `export const groups = ${JSON.stringify(groups)};\nexport const rows = ${JSON.stringify(rows)};`;
    },
  };
}
