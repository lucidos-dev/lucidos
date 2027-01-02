import {
  WORKSPACE_CLIENT_ENGINE_CAPABILITIES,
  WORKSPACE_CLIENT_MIN_SUPPORTED_VERSION,
  WORKSPACE_CLIENT_VERSION,
} from '@lucidos/engine-constants';

export interface WorkspaceClientContract {
  min: number;
  max: number;
  capabilities: readonly string[];
}

const THIS_CLIENT: WorkspaceClientContract = {
  min: WORKSPACE_CLIENT_MIN_SUPPORTED_VERSION,
  max: WORKSPACE_CLIENT_VERSION,
  capabilities: WORKSPACE_CLIENT_ENGINE_CAPABILITIES,
};

function readContract(value: unknown): WorkspaceClientContract | null {
  if (!value || typeof value !== 'object') return null;
  const { min, max, capabilities } = value as Record<string, unknown>;
  if (!Number.isInteger(min) || !Number.isInteger(max) || !Array.isArray(capabilities)) return null;
  return { min: min as number, max: max as number, capabilities: capabilities as string[] };
}

export function clientSupportsEngine(advertised: unknown, client = THIS_CLIENT): boolean {
  const engine = readContract(advertised);
  if (engine === null) return false;
  return Math.max(engine.min, client.min) <= Math.min(engine.max, client.max)
    && client.capabilities.every((required) => engine.capabilities.includes(required));
}
