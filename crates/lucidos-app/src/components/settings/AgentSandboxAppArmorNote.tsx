import type { AgentSandboxAppArmor } from '../../api/client/chat';
import { CopyIcon } from '../shared/icons';

export function AgentSandboxAppArmorNote({ advice }: { advice: AgentSandboxAppArmor }) {
  const { executable } = advice;
  return (
    <div class="settings-row">
      <div class="settings-row-label markdown-content agent-sandbox-apparmor-note">
        <p><strong>AppArmor blocks part of the agent sandbox</strong></p>
        <p>Reviews cannot start, and folder-scoped triggers can change file metadata outside their allowed folders.</p>
        <p>Running engine: {executable === null ? 'path unavailable' : <code>{executable}</code>}</p>
        {advice.kind === 'profile-denied' ? (
          <>
            <p>
              AppArmor profile <code>{advice.profile}</code> refused <code>{advice.step}</code>.
              {advice.starting_profile && <> The engine started under <code>{advice.starting_profile}</code>.</>}
            </p>
            {advice.step === 'unshare' ? (
              <>
                <p>Ask your system administrator to add <code>userns,</code> to that profile and reload it. Restart this workspace to check again.</p>
                <p>This affects every process under that profile, which may include the gateway.</p>
              </>
            ) : (
              <p>Ask your system administrator to check why that profile refuses this step.</p>
            )}
          </>
        ) : advice.profile === null ? (
          <p>Lucidos cannot generate an AppArmor profile for this path. Ask your system administrator to check the engine's AppArmor configuration.</p>
        ) : (
          <>
            <ol>
              <li>Save the profile below as <code>/etc/apparmor.d/{advice.profile.filename}</code>.</li>
              <li>Load it: <code>sudo apparmor_parser -r /etc/apparmor.d/{advice.profile.filename}</code></li>
              <li>Restart this workspace so AppArmor attaches the profile to the engine.</li>
            </ol>
            <div class="code-block-wrapper" data-copy-code="">
              <div class="code-block-header">
                <span class="code-block-lang">AppArmor profile</span>
                <button
                  type="button"
                  class="copy-btn code-block-copy-btn"
                  aria-label="Copy AppArmor profile"
                >
                  <CopyIcon />
                </button>
              </div>
              <pre><code>{advice.profile.text}</code></pre>
            </div>
            <ProfileInheritance />
          </>
        )}
      </div>
    </div>
  );
}

function ProfileInheritance() {
  return (
    <p>
      The engine and every process it starts, including agents, can create user namespaces under this rule.
      Landlock still confines agents' file access and blocks mounts. The gateway does not get this profile.
    </p>
  );
}
