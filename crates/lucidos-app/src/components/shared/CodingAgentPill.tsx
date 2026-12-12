import type { CodingAgent } from '../../api/types';
import { CODING_AGENT_NAME } from '../../utils/formatChannel';
import { CodingAgentIcon } from './ThreadTypeIcon';

type CodingAgentPillProps = {
  agent: CodingAgent;
  label?: string;
  tooltip?: string;
  class?: string;
  active?: boolean;
  disabled?: boolean;
  ariaHidden?: boolean;
  onMouseDown?: (e: MouseEvent) => void;
  onClick?: () => void;
};

export function CodingAgentPill({
  agent,
  label = CODING_AGENT_NAME[agent],
  tooltip,
  class: extraClass,
  active,
  disabled,
  ariaHidden,
  onMouseDown,
  onClick,
}: CodingAgentPillProps) {
  const interactive = onClick !== undefined || disabled === true;
  const classes = `coding-agent-pill${active ? ' active' : ''}${extraClass ? ` ${extraClass}` : ''}`;
  const body = (
    <>
      <CodingAgentIcon agent={agent} />
      <span class="coding-agent-pill-label">{label}</span>
    </>
  );
  if (interactive) {
    return (
      <button
        type="button"
        class={classes}
        data-coding-agent={agent}
        aria-pressed={active === true}
        disabled={disabled}
        onMouseDown={onMouseDown}
        onClick={onClick}
      >
        {body}
      </button>
    );
  }
  return (
    <span
      class={classes}
      data-coding-agent={agent}
      role={ariaHidden ? undefined : 'img'}
      aria-label={ariaHidden ? undefined : label}
      aria-hidden={ariaHidden || undefined}
      data-tooltip={ariaHidden ? undefined : tooltip}
    >
      {body}
    </span>
  );
}
