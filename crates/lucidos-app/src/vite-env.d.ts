/// <reference types="vite/client" />

declare module 'virtual:build-id' {
  export const CLIENT_BUILD_ID: string;
}

declare module 'virtual:emoji-data' {
  export const groups: string[];
  export const rows: [emoji: string, name: string, shortcodes: string[], keywords: string[], group: number][];
}
