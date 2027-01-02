import { workspaceSignal } from './workspaceState';

export class ApprovalAttestationError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'ApprovalAttestationError';
  }
}

export class ApprovalAttestationCancelled extends ApprovalAttestationError {
  constructor() {
    super('Approval session confirmation was cancelled');
    this.name = 'ApprovalAttestationCancelled';
  }
}

export interface ApprovalOobPrompt {
  kind: 'oob';
  purpose: 'session' | 'passkey-enrollment';
  confirmationId: string;
  code: string;
  expiresInSecs: number;
  cancel: () => void;
}

export interface ApprovalWebAuthnPrompt {
  kind: 'webauthn';
  errorMessage: string | null;
  busy: boolean;
  retryWebAuthn: () => void;
  useOobCode: () => void;
  reEnrollPasskey?: () => void;
  cancel: () => void;
}

export interface ApprovalBootstrapPrompt {
  kind: 'pair-again';
  errorMessage: string | null;
  busy: boolean;
  useCode: () => void;
  useSessionCode?: () => void;
  cancel: () => void;
}

export type PairingApprovalPrompt =
  | {
      kind: 'pairing-setup';
      errorMessage: string | null;
      state: 'preparing' | 'creating' | 'ready';
      createPasskey: () => void;
      later: () => void | false;
    }
  | {
      kind: 'pairing-result';
      result: 'enrolled' | 'timed-out';
      errorMessage: string | null;
      continueToWorkspace: () => void;
    };

export type ApprovalPrompt = ApprovalOobPrompt | ApprovalWebAuthnPrompt | ApprovalBootstrapPrompt;

export const approvalPrompt = workspaceSignal<ApprovalPrompt | null>(() => null);
