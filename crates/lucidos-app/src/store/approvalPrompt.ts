import { signal } from '@preact/signals';

export class ApprovalAttestationError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'ApprovalAttestationError';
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
  mode: 'enroll' | 'assert';
  errorMessage: string | null;
  busy: boolean;
  retryWebAuthn: () => void;
  useOobCode: () => void;
  reEnrollPasskey?: () => void;
  cancel: () => void;
}

export type ApprovalPrompt = ApprovalOobPrompt | ApprovalWebAuthnPrompt;

export const approvalPrompt = signal<ApprovalPrompt | null>(null);
