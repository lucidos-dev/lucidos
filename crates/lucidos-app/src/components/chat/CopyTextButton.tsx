import { CopyIcon } from '../shared/icons';

export function CopyTextButton({ label, onCopy }: { label: string; onCopy: () => void }) {
  return (
    <button type="button" class="icon-btn inline-icon copy-text" aria-label={label} data-tooltip={label}
      onClick={(e) => {
        e.stopPropagation();
        onCopy();
      }}><CopyIcon /></button>
  );
}
