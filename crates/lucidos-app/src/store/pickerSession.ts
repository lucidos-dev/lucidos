import { signal } from '@preact/signals';

export type PickerSession = 'checking' | 'paired' | 'unpaired' | 'unreachable';

export const pickerSession = signal<PickerSession>('checking');
