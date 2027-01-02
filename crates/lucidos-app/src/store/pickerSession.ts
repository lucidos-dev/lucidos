import { workspaceSignal } from './workspaceState';

export type PickerSession = 'checking' | 'paired' | 'unpaired' | 'unreachable';

export const pickerSession = workspaceSignal<PickerSession>(() => 'checking');
