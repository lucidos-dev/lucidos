import { focusedThreadId, visibleWorkspaceName } from '../../store/store';
import { openInWorkspace } from '../../store/openInWorkspace';
import { WORKSPACE_ID } from '../../utils/basePath';

export function WorkspaceRefusedNotice() {
  const name = visibleWorkspaceName.value;
  const openItsPage = () => {
    void openInWorkspace({
      route: WORKSPACE_ID!, name, threadId: focusedThreadId.peek() ?? undefined, ownPage: true,
    });
  };
  return (
    <div class="thread-view">
      <div class="thread-content-wrap">
        <div class="thread-content visible">
          <div class="thread-empty-state thread-empty-error" role="status">
            <p>{name} needs an update</p>
            <button class="action-btn" onClick={openItsPage}>Open its page</button>
          </div>
        </div>
      </div>
    </div>
  );
}
