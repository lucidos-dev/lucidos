import { useEffect, useState } from 'preact/hooks';
import { useUnsavedEdit } from '../../hooks/useUnsavedEdit';
import { activeInlineForm, closeInlineForm } from '../../store/store';
import { prefetchWhenIdle } from '../../utils/idlePrefetch';
import { lazyComponent } from '../../utils/lazyComponent';
import { pageSetup } from '../../store/workspaceState';

const CredentialModal = lazyComponent(() => import('../credentials/CredentialModal').then(m => m.CredentialModal));
const AppUiEditModal = lazyComponent(() => import('../apps/AppUiEditModal').then(m => m.AppUiEditModal));
const NewAppModal = lazyComponent(() => import('../apps/NewAppModal').then(m => m.NewAppModal));
const TriggerDetails = lazyComponent(() => import('../triggers/TriggerDetails').then(m => m.TriggerDetails));
const EmailConfirmModal = lazyComponent(() => import('../email/EmailConfirmModal').then(m => m.EmailConfirmModal));
const PluginInstallPanel = lazyComponent(() => import('../plugins/PluginInstallPanel').then(m => m.PluginInstallPanel));
const PluginUninstallPanel = lazyComponent(() => import('../plugins/PluginUninstallPanel').then(m => m.PluginUninstallPanel));

pageSetup(() => prefetchWhenIdle(CredentialModal));

export function closeInlineFormOnEscape(e: Pick<KeyboardEvent, 'key' | 'defaultPrevented'>): void {
  if (e.key === 'Escape' && !e.defaultPrevented && activeInlineForm.value) {
    closeInlineForm();
  }
}

export function InlineForm() {
  const form = activeInlineForm.value;
  const [edited, setEdited] = useState<typeof form>(null);
  useUnsavedEdit(form !== null && edited === form);

  useEffect(() => {
    const noteEdit = (e: Event) => {
      if (e.target instanceof Element && e.target.closest('.content-pane-body')) setEdited(activeInlineForm.peek());
    };
    document.addEventListener('input', noteEdit);
    return () => document.removeEventListener('input', noteEdit);
  }, []);

  useEffect(() => {
    document.addEventListener('keydown', closeInlineFormOnEscape);
    return () => document.removeEventListener('keydown', closeInlineFormOnEscape);
  }, []);

  if (!form) return null;

  switch (form.type) {
    case 'credential': return <CredentialModal />;
    case 'app-edit': return <AppUiEditModal />;
    case 'new-app': return <NewAppModal />;
    case 'trigger': return <TriggerDetails key={form.triggerId ?? 'new'} />;
    case 'email-confirm':
      return (
        <EmailConfirmModal
          key={JSON.stringify([form.request.account, form.request.to, form.request.subject, form.request.body])}
        />
      );
    case 'plugin-install': return <PluginInstallPanel />;
    case 'plugin-uninstall': return <PluginUninstallPanel />;
  }
}
