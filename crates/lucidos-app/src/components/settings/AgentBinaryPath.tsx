import { useCallback, useState } from 'preact/hooks';
import { setPreference, deletePreference } from '../../api/client';
import { useServerBackedField } from '../../hooks/useServerBackedField';
import { showToast } from '../../store/store';
import { errorDetail } from '../../utils/errorDetail';
import { SkBlock } from '../shared/Skeleton';

function samePath(a: string, b: string): boolean {
  return a.trim() === b.trim();
}

export function AgentBinaryPath({ pref, label, stored, placeholder, clearedToast, onChanged }: {
  pref: string;
  label: string;
  stored: string;
  placeholder: string;
  clearedToast?: string;
  onChanged: () => void;
}) {
  const [input, setInput] = useServerBackedField(stored, samePath);
  const [busy, setBusy] = useState(false);

  const save = useCallback(async () => {
    const value = input.trim();
    if (!value) return;
    setBusy(true);
    try {
      const result = await setPreference(pref, value);
      if (!result.success) {
        showToast(result.error || `Failed to save ${label} path`, 'error');
        return;
      }
      showToast(`${label} path saved — applies to new sessions`, 'success');
      onChanged();
    } catch (e) {
      showToast(`Failed to save ${label} path: ${errorDetail(e)}`, 'error');
    } finally {
      setBusy(false);
    }
  }, [pref, label, input, onChanged]);

  const clear = useCallback(async () => {
    setBusy(true);
    try {
      const result = await deletePreference(pref);
      if (!result.success) {
        showToast(result.error || `Failed to clear ${label} path`, 'error');
        return;
      }
      showToast(clearedToast ?? `${label} path cleared — auto-detecting again`, 'success');
      setInput('');
      onChanged();
    } catch (e) {
      showToast(`Failed to clear ${label} path: ${errorDetail(e)}`, 'error');
    } finally {
      setBusy(false);
    }
  }, [pref, label, clearedToast, onChanged, setInput]);

  const trimmed = input.trim();
  const dirty = trimmed !== stored;
  return (
    <div class="coding-agent-row-controls">
      <SkBlock w="100%" h="2rem" round>
        <input
          class="device-name-input"
          type="text"
          aria-label={`${label} binary path`}
          placeholder={placeholder}
          value={input}
          onInput={(e) => setInput((e.target as HTMLInputElement).value)}
        />
      </SkBlock>
      <div class="list-row-actions">
        <SkBlock w="3.5rem" h="2rem" round>
          <button
            class="action-btn action-btn-confirm"
            disabled={busy || !dirty || !trimmed}
            onClick={save}
          >
            Save
          </button>
        </SkBlock>
        <SkBlock w="3.75rem" h="2rem" round>
          <button
            class="action-btn action-btn-danger"
            disabled={busy || !stored}
            onClick={clear}
          >
            Clear
          </button>
        </SkBlock>
      </div>
    </div>
  );
}
