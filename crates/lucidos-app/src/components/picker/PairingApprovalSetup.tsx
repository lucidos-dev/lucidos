import { useEffect, useState } from 'preact/hooks';
import { startPairingApprovalSetup, type SessionApprovalKey } from '../../store/approvalKey';
import type { PairingApprovalPrompt } from '../../store/approvalPrompt';
import { ApprovalOobModal } from '../shared/ApprovalOobModal';
import { useUncoverOnPaint } from './useUncoverOnPaint';

export function PairingApprovalSetup({ approvalKey, onPaired }: { approvalKey: SessionApprovalKey; onPaired: () => void }) {
  const [prompt, setPrompt] = useState<PairingApprovalPrompt | null>(null);
  useEffect(() => startPairingApprovalSetup(approvalKey, setPrompt, onPaired), [approvalKey, onPaired]);
  useUncoverOnPaint(Boolean(prompt));
  return prompt && <div class="pairing-gate"><ApprovalOobModal prompt={prompt} /></div>;
}
