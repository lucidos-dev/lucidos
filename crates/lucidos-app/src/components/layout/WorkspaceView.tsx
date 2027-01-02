import { Fragment, type ComponentChildren } from 'preact';
import { boundViews } from '../../store/boundViews';

interface WorkspaceViewProps {
  children: ComponentChildren;
  entering?: ComponentChildren;
}

export function WorkspaceView({ children, entering }: WorkspaceViewProps) {
  const { generation, phase } = boundViews.value;
  if (phase === 'gone') return null;
  if (phase === 'entering') return <Fragment key={`entering-${generation}`}>{entering}</Fragment>;
  return <Fragment key={generation}>{children}</Fragment>;
}
