export type AudioContextCtor = new (options?: AudioContextOptions) => AudioContext;

export function audioContextCtor(): AudioContextCtor | null {
  if (typeof window === 'undefined') return null;
  const legacy = (window as { webkitAudioContext?: AudioContextCtor }).webkitAudioContext;
  return (window.AudioContext as AudioContextCtor | undefined) ?? legacy ?? null;
}
