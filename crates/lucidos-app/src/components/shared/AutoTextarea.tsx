import { useAutoResizeTextarea } from '../../hooks/useAutoResizeTextarea';
import { PROSE_TEXT_ATTRS } from '../../utils/noAutofill';

interface Props {
  id?: string;
  value: string;
  onInput: (value: string) => void;
  placeholder?: string;
  required?: boolean;
  disabled?: boolean;
}

export function AutoTextarea({ id, value, onInput, placeholder, required, disabled }: Props) {
  const ref = useAutoResizeTextarea(value);

  function handleInput(e: Event) {
    onInput((e.target as HTMLTextAreaElement).value);
  }

  function handleKeyDown(e: KeyboardEvent) {
    if (e.key === 'Enter' && !e.shiftKey) {
      const form = ref.current?.form;
      if (form) {
        e.preventDefault();
        form.requestSubmit();
      }
    }
  }

  return (
    <textarea
      id={id}
      ref={ref}
      class="auto-textarea"
      value={value}
      onInput={handleInput}
      onKeyDown={handleKeyDown}
      placeholder={placeholder}
      required={required}
      disabled={disabled}
      rows={1}
      {...PROSE_TEXT_ATTRS}
    />
  );
}
