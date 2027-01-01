import { useRef, useEffect, useState } from 'preact/hooks';
import type { ComponentChildren } from 'preact';
import { checkEngineVersion } from '../../store/actions/engine-update';
import { activeInlineForm, closeInlineFormIfActive, credentials, knownOAuthProviders, showToast, type OriginSetup } from '../../store/store';
import {
  closeCredentialForm,
  submitNewCredential,
  submitCredentialEdit,
  submitRequestedCredential,
  loadCredentials,
} from '../../store/actions/credentials';
import { loadKnownOAuthProviders } from '../../store/actions/oauth';
import {
  describeMissingFields,
  isKnownProvidersOwn,
  oauthClientSubmitError,
  rowForService,
  secretIsExpected,
} from './oauthClientForm';
import { MailServerList, useMailServers } from './MailServerList';
import { ConsoleLink } from './providerConsoleHint';
import { FieldLabel } from '../shared/Explainer';
import { FormSkeleton } from '../shared/FormSkeleton';
import { LoadingFade } from '../shared/LoadingFade';
import { loadedOr, toFailed } from '../../store/types';
import type { AuthType, CredentialInfo, CredentialRequest, EmailAccountInfo, Loadable } from '../../store/types';
import { ApiError, getCredentialValue, getEmailAccount, saveOriginAccess } from '../../api/client';
import type { UpdateCredentialBody } from '../../api/client/settings';
import { Dropdown } from '../shared/Dropdown';
import { copyToClipboard } from '../../utils/clipboard';
import { SecretField } from './SecretField';
import { isMobile } from '../../utils/viewport';
import { pickCredentialAutofocus } from './credentialAutofocus';
import {
  parseSecret,
  buildSecret,
  emptyFields,
  webRedirectUriFor,
  webRedirectUriLines,
  type CredentialFields,
} from './credentialSecret';
import { OAUTH_WEB_CALLBACK_PATH } from '../../generated/gateway-constants';
import {
  addScopeRow,
  initialScopeRows,
  removeScopeRow,
  setScopeRow,
  submittedScopes,
} from './credentialScopes';
import { LoadableError } from '../shared/LoadableError';
import { inlineFormKey } from '../layout/contentViewKey';
import { linkifyText } from '../shared/linkifyText';
import { useDelayedFlag } from '../../hooks/useDelayedLoading';

export function CredentialInstructions({ text, children }: { text?: string; children?: ComponentChildren }) {
  return <blockquote class="credential-instructions">{text ? linkifyText(text) : children}</blockquote>;
}

function OriginAccessForm({ guide, total }: OriginSetup) {
  const input = useRef<HTMLInputElement>(null);
  const pending = useRef(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const page = guide.token_page;
  useEffect(() => () => { if (!pending.current) void checkEngineVersion(); }, []);

  async function submit(event: Event) {
    event.preventDefault();
    const form = activeInlineForm.peek();
    if (pending.current || !form || !input.current) return;
    pending.current = true;
    setSaving(true);
    setError('');
    try {
      const { trusted } = await saveOriginAccess(guide.address, input.current.value.trim());
      closeInlineFormIfActive(form);
      const result = trusted
        ? `${total === 1 ? 'The commit matches' : `All ${total} commits match`} main there. Building the new version…`
        : 'Access works. Some commits still need your review.';
      showToast(result, 'success', { title: `Lucidos can now check ${guide.host}` });
      void checkEngineVersion();
    } catch (e) {
      const reason = e instanceof ApiError ? e.reason : 'Lucidos couldn’t check access. Try again.';
      if (activeInlineForm.peek() === form) setError(reason);
      else {
        showToast(reason, 'error');
        void checkEngineVersion();
      }
    } finally {
      pending.current = false;
      setSaving(false);
    }
  }

  return (
    <div class="inline-form protected-surface">
      <CredentialInstructions>
        {`Lucidos needs a read-only token to check commits on ${guide.host}/${guide.repository}.\n\n1. `}
        {page ? (
          <>
            <a class="accent-link" href={page.url} target="_blank" rel="noopener noreferrer">Create a token on {page.name}</a>
            {`. ${page.steps.map((step, i) => i ? `${i + 1}. ${step}` : step).join('\n')}`}
          </>
        ) : `Create a read-only token for this repository on ${guide.host} and copy it.`}
        {`\n${page ? page.steps.length + 1 : 2}. Come back here, paste it below and save.`}
        {!page && `\n\nIf your server requires a username, cancel and use Add Credential or edit the existing credential instead. Choose Basic Auth, enter username:token and set Base URLs to ${guide.address}.`}
      </CredentialInstructions>
      {error && <p class="form-error" role="alert">{error}</p>}
      <form onSubmit={submit}>
        <SecretField label={<label>Token</label>} inputRef={input} initialValue="" placeholder="Paste the token" references={guide.references} required />
        <div class="form-actions">
          <button type="button" class="btn-cancel" disabled={saving} onClick={closeCredentialForm}>Cancel</button>
          <button type="submit" class="btn-save" disabled={saving}>{saving ? 'Checking…' : 'Save and check'}</button>
        </div>
      </form>
    </div>
  );
}

/** The `email_accounts.name` an `email_password` credential belongs to.
 *
 *  Normally the identity function: the service name IS the account name, since
 *  `auth_type` carries what the old `email:` prefix used to say. The strip is
 *  the frontend half of a temporary measure in `docs/temporary-measures.md`:
 *  the "`email:`-prefixed credential fallback in `get_email_password`". It
 *  covers the rows the prefix migration left alone, because their bare name
 *  was already taken. Without it, opening such a credential for edit 404s on
 *  the server-settings fetch. Mirrors
 *  `EmailStore::account_name_for_credential`; remove the two together. */
function emailAccountName(serviceName: string): string {
  return serviceName.startsWith('email:') ? serviceName.slice('email:'.length) : serviceName;
}

export function CredentialModal() {
  const form = activeInlineForm.value;
  if (form?.type !== 'credential') return null;

  if (form.origin) return <OriginAccessForm key={form.origin.guide.address} {...form.origin} />;
  if (form.editing) return <CredentialStoredLoader key={form.editing} credentialId={form.editing} />;

  const targetedRow = form.request?.existing_credential_id;
  if (targetedRow) {
    return (
      <CredentialStoredLoader
        key={targetedRow}
        credentialId={targetedRow}
        request={form.request}
      />
    );
  }

  return (
    <CredentialFormInner
      key={inlineFormKey(form)}
      editing={undefined}
      request={form.request}
      existingCred={null}
      initialFields={emptyFields()}
      emailInfo={null}
    />
  );
}

interface EditData {
  fields: CredentialFields;
  emailInfo: EmailAccountInfo | null;
}

const CREDENTIAL_FORM_FIELDS = [{ label: 'Service Name' }, { label: 'Base URLs' }, { label: 'Auth Type' }, {}];

function CredentialStoredLoader({
  credentialId,
  request,
}: {
  credentialId: string;
  request?: CredentialRequest;
}) {
  const credLoadable = credentials.value;
  const [data, setData] = useState<Loadable<EditData>>({ status: 'not-loaded' });
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    if (credLoadable.status === 'not-loaded') void loadCredentials();
  }, [credLoadable.status]);

  const creds = loadedOr(credLoadable, []);
  const existingCred =
    credLoadable.status === 'loaded' ? creds.find((c) => c.id === credentialId) ?? null : null;

  useEffect(() => {
    if (credLoadable.status !== 'loaded') return;
    if (!existingCred) {
      setData({ status: 'failed', error: 'Credential not found' });
      return;
    }
    let cancelled = false;
    setData({ status: 'loading' });
    (async () => {
      try {
        const secret = await getCredentialValue(credentialId);
        const fields = parseSecret(existingCred.auth_type, secret.auth_value);
        const emailInfo =
          existingCred.auth_type === 'email_password'
            ? await getEmailAccount(emailAccountName(existingCred.service_name))
            : null;
        if (!cancelled) setData({ status: 'loaded', data: { fields, emailInfo } });
      } catch (e) {
        if (!cancelled) setData(toFailed(e));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [credLoadable.status, credentialId, existingCred?.auth_type, attempt]);

  const showLoading = useDelayedFlag(
    credLoadable.status !== 'loaded' || data.status !== 'loaded' || !existingCred,
  );

  if (credLoadable.status === 'failed') {
    return (
      <div class="inline-form protected-surface">
        <LoadableError
          error={credLoadable.error}
          noun="credentials"
          onRetry={() => void loadCredentials()}
        />
      </div>
    );
  }
  if (data.status === 'failed') {
    return (
      <div class="inline-form protected-surface">
        <LoadableError
          error={data.error}
          noun="credential"
          onRetry={() => setAttempt((n) => n + 1)}
        />
      </div>
    );
  }
  return (
    <LoadingFade showSkeleton={showLoading} skeleton={<FormSkeleton fields={CREDENTIAL_FORM_FIELDS} />}>
      {credLoadable.status === 'loaded' && data.status === 'loaded' && existingCred && (
        <CredentialFormInner
          key={credentialId}
          editing={request ? undefined : credentialId}
          request={request}
          existingCred={existingCred}
          initialFields={data.data.fields}
          emailInfo={data.data.emailInfo}
        />
      )}
    </LoadingFade>
  );
}

interface CredentialFormInnerProps {
  editing?: string;
  request?: CredentialRequest;
  existingCred: CredentialInfo | null;
  initialFields: CredentialFields;
  emailInfo: EmailAccountInfo | null;
}

function CredentialFormInner({
  editing,
  request,
  existingCred,
  initialFields,
  emailInfo,
}: CredentialFormInnerProps) {
  const initialService = existingCred?.service_name || request?.service || '';
  const initialBaseUrls = initialScopeRows(request?.base_urls, existingCred?.base_urls);
  const addingBaseUrls = request?.adding_base_urls ?? [];
  const initialAuthType = existingCred?.auth_type || request?.auth_type || 'api_key';
  const initialAuthHeader = existingCred?.auth_header || 'Authorization';
  const initialEnvVarName = existingCred?.env_var_name || request?.env_var_name || '';
  const serviceDisabled = !!editing || !!request?.service;

  const instructions = request?.prompt || null;
  const oauthDefaults = request?.defaults;
  const hasPrefilledEndpoints = !!(oauthDefaults?.auth_url || oauthDefaults?.token_url);
  const initialAuthUrl = initialFields.authUrl || oauthDefaults?.auth_url || '';
  const initialTokenUrl = initialFields.tokenUrl || oauthDefaults?.token_url || '';
  const initialUserinfoUrl = initialFields.userinfoUrl || oauthDefaults?.userinfo_url || '';
  const initialUserinfoMethod =
    initialFields.userinfoMethod || oauthDefaults?.userinfo_method || 'GET';
  const initialAuthorizeParams =
    initialFields.authorizeParams || oauthDefaults?.authorize_params || '';
  const initialRedirectUri = initialFields.redirectUri || oauthDefaults?.redirect_uri || '';
  const [webRedirectUris, setWebRedirectUris] = useState(initialFields.webRedirectUris);
  const thisPageWebUri =
    window.location.protocol === 'https:' ? webRedirectUriFor(window.location.origin) : '';
  const thisPageListed = webRedirectUriLines(webRedirectUris).includes(thisPageWebUri);

  const [selectedAuthType, setSelectedAuthType] = useState<AuthType>(initialAuthType);
  const [baseUrls, setBaseUrls] = useState<string[]>(initialBaseUrls);

  const registryLoadable = knownOAuthProviders.value;
  const knownProviders =
    registryLoadable.status === 'loaded' ? registryLoadable.data.providers : [];
  const redirectUri =
    registryLoadable.status === 'loaded' ? registryLoadable.data.default_redirect_uri : '';
  const registryRow = rowForService(knownProviders, initialService);
  const repairNotice = describeMissingFields(request?.missing, {
    client_id: initialFields.clientId,
    auth_url: initialAuthUrl,
    token_url: initialTokenUrl,
  });
  const endpointsAreKnown = isKnownProvidersOwn(
    registryRow ? [registryRow] : knownProviders,
    {
      auth_url: initialAuthUrl,
      token_url: initialTokenUrl,
      userinfo_url: initialUserinfoUrl,
      redirect_uri: initialRedirectUri,
    },
  );
  const repairNamedEndpoints = !!request?.missing?.some(
    (m) => m === 'auth_url' || m === 'token_url',
  );
  const [basedOn, setBasedOn] = useState('');
  const helpRow = registryRow ?? knownProviders.find((p) => p.id === basedOn);
  const expectsSecret = secretIsExpected(helpRow);

  useEffect(() => {
    if (registryLoadable.status === 'not-loaded') void loadKnownOAuthProviders();
  }, [registryLoadable.status]);

  function applyBaseProvider(id: string) {
    setBasedOn(id);
    const row = knownProviders.find((p) => p.id === id);
    if (!row) return;
    setBaseUrls([row.base_url]);
    if (authUrlRef.current) authUrlRef.current.value = row.auth_url;
    if (tokenUrlRef.current) tokenUrlRef.current.value = row.token_url;
    if (userinfoUrlRef.current) userinfoUrlRef.current.value = row.userinfo_url ?? '';
    if (authorizeParamsRef.current) authorizeParamsRef.current.value = row.authorize_params ?? '';
    if (redirectUriRef.current) redirectUriRef.current.value = row.redirect_uri ?? '';
    setUserinfoMethod(row.userinfo_method ?? 'GET');
  }

  function copyRedirectUri() {
    copyToClipboard(redirectUri, 'Redirect URI copied to clipboard');
  }

  const serviceRef = useRef<HTMLInputElement>(null);
  const authHeaderRef = useRef<HTMLInputElement>(null);
  const envVarNameRef = useRef<HTMLInputElement>(null);
  const valueRef = useRef<HTMLInputElement>(null);
  const usernameRef = useRef<HTMLInputElement>(null);
  const passwordRef = useRef<HTMLInputElement>(null);
  const clientIdRef = useRef<HTMLInputElement>(null);
  const clientSecretRef = useRef<HTMLInputElement>(null);
  const authUrlRef = useRef<HTMLInputElement>(null);
  const tokenUrlRef = useRef<HTMLInputElement>(null);
  const userinfoUrlRef = useRef<HTMLInputElement>(null);
  const [userinfoMethod, setUserinfoMethod] = useState<string>(initialUserinfoMethod);
  const authorizeParamsRef = useRef<HTMLInputElement>(null);
  const redirectUriRef = useRef<HTMLInputElement>(null);
  const emailAddressRef = useRef<HTMLInputElement>(null);
  const imapHostRef = useRef<HTMLInputElement>(null);
  const imapPortRef = useRef<HTMLInputElement>(null);
  const smtpHostRef = useRef<HTMLInputElement>(null);
  const smtpPortRef = useRef<HTMLInputElement>(null);
  const emailUsernameRef = useRef<HTMLInputElement>(null);
  const useTlsRef = useRef<HTMLInputElement>(null);
  const requireConfirmRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!request) return;
    const target = pickCredentialAutofocus(selectedAuthType, isMobile());
    if (target === 'username') usernameRef.current?.focus();
    else if (target === 'clientId') clientIdRef.current?.focus();
    else if (target === 'authValue') valueRef.current?.focus();
  }, [request, selectedAuthType]);

  const isEmailPassword = selectedAuthType === 'email_password';
  const isPassword = selectedAuthType === 'password';
  const isOAuthClient = selectedAuthType === 'oauth_client';
  const isSecret = selectedAuthType === 'secret';
  const isSingleValue = !isEmailPassword && !isPassword && !isOAuthClient;
  const showEmailSettings = isEmailPassword && !!editing;
  const asksMailPassword = isEmailPassword && !editing;
  const { servers: mailServers, reread: rereadMailServers } = useMailServers(
    asksMailPassword ? emailAccountName(initialService) : null,
  );
  const mailServersUnseen = asksMailPassword && mailServers.status !== 'loaded';

  function getAuthLabel(authType: string): string {
    switch (authType) {
      case 'api_key': return 'API Key';
      case 'bearer': return 'Bearer Token';
      case 'basic': return 'Username:Password';
      case 'email_password': return 'App Password';
      case 'secret': return 'Secret';
      default: return 'Token';
    }
  }

  function getAuthPlaceholder(authType: string): string {
    switch (authType) {
      case 'api_key': return 'Enter your API key';
      case 'bearer': return 'Enter your bearer token';
      case 'basic': return 'Enter as username:password';
      case 'email_password': return 'Enter your app password';
      case 'secret': return 'Paste the shared secret';
      default: return 'Enter your token or API key';
    }
  }

  function collectFields(): CredentialFields {
    return {
      value: valueRef.current?.value || '',
      username: usernameRef.current?.value || '',
      password: passwordRef.current?.value || '',
      clientId: clientIdRef.current?.value || '',
      clientSecret: clientSecretRef.current?.value || '',
      authUrl: authUrlRef.current?.value.trim() || '',
      tokenUrl: tokenUrlRef.current?.value.trim() || '',
      userinfoUrl: userinfoUrlRef.current?.value.trim() || '',
      userinfoMethod,
      authorizeParams: authorizeParamsRef.current?.value.trim() || '',
      redirectUri: redirectUriRef.current?.value.trim() || '',
      webRedirectUris,
    };
  }

  async function handleSubmit(e: Event) {
    e.preventDefault();
    if (mailServersUnseen) return;
    const service = serviceRef.current?.value.trim() || '';
    const scopes = selectedAuthType === 'secret' ? [] : submittedScopes(baseUrls);
    if (selectedAuthType !== 'secret' && scopes.length === 0) {
      showToast('Add at least one base URL, or pick the Secret auth type.', 'error');
      return;
    }
    const authType = selectedAuthType;
    const fields = collectFields();
    const envVarName = isEmailPassword ? undefined : envVarNameRef.current?.value.trim() || undefined;

    if (authType === 'oauth_client') {
      const refusal = oauthClientSubmitError(fields, !!editing);
      if (refusal) {
        showToast(refusal, 'error');
        return;
      }
    } else if (authType === 'password') {
      if (!editing && (!fields.username || !fields.password)) return;
    }

    const authValue = buildSecret(authType, fields);

    if (editing) {
      const email = showEmailSettings
        ? {
            email_address: emailAddressRef.current?.value.trim() || '',
            imap_host: imapHostRef.current?.value.trim() || '',
            imap_port: parseInt(imapPortRef.current?.value || '', 10) || 993,
            smtp_host: smtpHostRef.current?.value.trim() || '',
            smtp_port: parseInt(smtpPortRef.current?.value || '', 10) || 465,
            username: emailUsernameRef.current?.value.trim() || '',
            use_tls: useTlsRef.current?.checked ?? true,
            require_send_confirmation: requireConfirmRef.current?.checked ?? true,
          }
        : undefined;

      if (email && (!email.email_address || !email.imap_host || !email.smtp_host)) {
        showToast('Email address, IMAP host and SMTP host are required.', 'error');
        return;
      }

      const body: UpdateCredentialBody = {
        base_urls: scopes,
        auth_type: authType,
        auth_header: authHeaderRef.current?.value.trim() || initialAuthHeader,
        auth_value: authValue,
        email,
        env_var_name: envVarName,
      };
      await submitCredentialEdit(editing, body);
    } else if (request) {
      const mailDestination =
        asksMailPassword && mailServers.status === 'loaded' ? mailServers.data : undefined;
      const saved = await submitRequestedCredential(
        request,
        service,
        scopes,
        authType,
        authValue,
        envVarName,
        authHeaderRef.current?.value.trim() || initialAuthHeader,
        mailDestination,
      );
      if (!saved && mailDestination) rereadMailServers();
    } else {
      await submitNewCredential(service, scopes, authType, authValue, envVarName);
    }
  }

  return (
    <div class="inline-form protected-surface">
      {instructions && <CredentialInstructions text={instructions} />}
      <form onSubmit={handleSubmit}>
        {!isEmailPassword && (
          <>
            <div class="form-group">
              <label>Service Name</label>
              <input
                ref={serviceRef}
                type="text"
                defaultValue={initialService}
                disabled={serviceDisabled}
                placeholder="e.g. GitHub, Jira"
                required
              />
            </div>
            {!isSecret && (
            <div class="form-group">
              <FieldLabel
                title="Base URLs"
                label={<>Base URLs {baseUrls.length > 1 && <span class="form-hint">({baseUrls.length})</span>}</>}
              >
                  <p>
                    The credential is sent to these and nowhere else. A request
                    to any other host is refused.
                  </p>
                  <p>
                    Add one per hostname the provider uses. Binance signs spot
                    calls at <code>https://api.binance.com</code> and futures
                    calls at <code>https://fapi.binance.com</code> with the same
                    key.
                  </p>
              </FieldLabel>
              {addingBaseUrls.length > 0 && (
                <p class="credential-scope-notice">
                  Adding {addingBaseUrls.join(', ')} to the hosts this credential
                  may be sent to.
                </p>
              )}
              <div class="credential-scope-rows">
              {baseUrls.map((value, index) => (
                <div class="removable-input-row" key={index}>
                  <input
                    type="url"
                    value={value}
                    onInput={(e) =>
                      setBaseUrls((rows) =>
                        setScopeRow(rows, index, (e.target as HTMLInputElement).value),
                      )
                    }
                    placeholder="e.g. https://api.github.com"
                  />
                  {baseUrls.length > 1 && (
                    <button
                      type="button"
                      class="action-btn action-btn-danger"
                      aria-label={`Remove base URL ${index + 1}`}
                      onClick={() => setBaseUrls((rows) => removeScopeRow(rows, index))}
                    >Remove</button>
                  )}
                </div>
              ))}
              </div>
              <button
                type="button"
                class="action-btn credential-scope-add"
                onClick={() => setBaseUrls(addScopeRow)}
              >Add another host</button>
            </div>
            )}
            <div class="form-group">
              <label>Auth Type</label>
              <Dropdown
                options={[
                  { value: 'api_key', label: 'API Key' },
                  { value: 'bearer', label: 'Bearer Token' },
                  { value: 'basic', label: 'Basic Auth' },
                  { value: 'password', label: 'Password' },
                  { value: 'oauth_client', label: 'OAuth Client' },
                  {
                    value: 'secret',
                    label: 'Secret',
                    description: 'A shared secret, signed with rather than sent',
                  },
                ]}
                value={selectedAuthType}
                onChange={(v) => setSelectedAuthType(v as AuthType)}
              />
            </div>
            <div class="form-group">
              <FieldLabel
                title="Env var name"
                label={<>Env var name <span class="form-hint">(optional)</span></>}
              >
                  <p>
                    Legacy alias for migration from <code>CRED_&lt;NAME&gt;</code>.
                    General scripts receive no stored credentials. Use the proxy or an engine broker.
                  </p>
              </FieldLabel>
              <input
                ref={envVarNameRef}
                type="text"
                defaultValue={initialEnvVarName}
                placeholder="MY_API_TOKEN"
              />
            </div>
          </>
        )}
        {isEmailPassword && (
          <>
            <input ref={serviceRef} type="hidden" value={initialService} />
          </>
        )}
        {asksMailPassword && (
          <MailServerList servers={mailServers} onRetry={rereadMailServers} />
        )}
        {showEmailSettings && (
          <>
            <div class="form-group">
              <label>Email Address</label>
              <input ref={emailAddressRef} type="email" defaultValue={emailInfo?.email_address || ''} placeholder="name@example.com" required />
            </div>
            <div class="form-group">
              <label>IMAP Host</label>
              <input ref={imapHostRef} type="text" defaultValue={emailInfo?.imap_host || ''} placeholder="imap.example.com" required />
            </div>
            <div class="form-group">
              <label>IMAP Port</label>
              <input ref={imapPortRef} type="number" defaultValue={String(emailInfo?.imap_port ?? 993)} placeholder="993" />
            </div>
            <div class="form-group">
              <label>SMTP Host</label>
              <input ref={smtpHostRef} type="text" defaultValue={emailInfo?.smtp_host || ''} placeholder="smtp.example.com" required />
            </div>
            <div class="form-group">
              <label>SMTP Port</label>
              <input ref={smtpPortRef} type="number" defaultValue={String(emailInfo?.smtp_port ?? 465)} placeholder="465" />
            </div>
            <div class="form-group">
              <label>Username</label>
              <input ref={emailUsernameRef} type="text" defaultValue={emailInfo?.username || ''} placeholder="usually the full email address" />
            </div>
            <div class="form-group">
              <label class="form-checkbox-row">
                <input ref={useTlsRef} type="checkbox" defaultChecked={emailInfo?.use_tls ?? true} />
                Use TLS/SSL
              </label>
            </div>
            <div class="form-group">
              <label class="form-checkbox-row">
                <input ref={requireConfirmRef} type="checkbox" defaultChecked={emailInfo?.require_send_confirmation ?? true} />
                Require confirmation before sending mail
              </label>
            </div>
          </>
        )}
        {isOAuthClient ? (
          <>
            {repairNotice && <p class="credential-repair-notice">{repairNotice}</p>}
            <p class="credential-grant-note">
              Saving this grants no access. Access is granted only when you connect
              an account and approve it on the provider's consent screen.
            </p>
            {helpRow && (
              <div class="credential-console-help">
                <ConsoleLink row={helpRow} />
                {helpRow.setup_hint && <p>{helpRow.setup_hint}</p>}
                {helpRow.permissions_hint && <p>{helpRow.permissions_hint}</p>}
                {redirectUri && (
                  <div class="credential-redirect-uri">
                    <span class="label">Redirect URI</span>
                    <code>{redirectUri}</code>
                    <button
                      type="button"
                      class="action-btn"
                      onClick={() => void copyRedirectUri()}
                    >Copy</button>
                  </div>
                )}
              </div>
            )}
            {!registryRow && !editing && knownProviders.length > 0 && (
              <div class="form-group">
                <FieldLabel
                  title="Runs on"
                  label={<>Runs on <span class="form-hint">(optional)</span></>}
                >
                    <p>
                      Pick the service this connection actually signs in to, and its
                      endpoints fill in below.
                    </p>
                    <p>
                      Use this for a separate, narrowly-scoped connection you want held
                      apart from your everyday one.
                    </p>
                </FieldLabel>
                <Dropdown
                  options={[
                    { value: '', label: 'A provider Lucidos does not know' },
                    ...knownProviders.map((p) => ({ value: p.id, label: p.label })),
                  ]}
                  value={basedOn}
                  onChange={applyBaseProvider}
                />
              </div>
            )}
            <div class="form-group">
              <label>Client ID</label>
              <input
                ref={clientIdRef}
                type="text"
                defaultValue={initialFields.clientId}
                placeholder="Enter your OAuth Client ID"
                required={!editing}
              />
            </div>
            <SecretField
              label={
                <FieldLabel
                  title="Client Secret"
                  label={
                    <>
                      Client Secret{' '}
                      <span class="form-hint">
                        {expectsSecret ? '(required by this provider)' : '(optional)'}
                      </span>
                    </>
                  }
                >
                    <p>
                      {expectsSecret
                        ? "This provider's app registrations are confidential clients, so the "
                          + 'secret is part of the registration rather than an extra.'
                        : "Leave blank when the provider's app registration is a desktop or native app: "
                          + 'Lucidos then connects as a public client using PKCE instead of a secret.'}
                    </p>
                </FieldLabel>
              }
              inputRef={clientSecretRef}
              initialValue={initialFields.clientSecret}
              placeholder={
                expectsSecret
                  ? 'Paste the secret generated with the client ID'
                  : 'Leave blank for a desktop/native app'
              }
            />
            <div class="form-group">
              <FieldLabel
                title="Web redirect URIs"
                label={<>Web redirect URIs <span class="form-hint">(optional)</span></>}
              >
                  <p>
                    For connecting from a phone, or any browser on a computer not running
                    Lucidos. A browser on this computer uses the loopback redirect URI.
                  </p>
                  <p>
                    Register each one on a Web client in the provider's console, one per
                    line. A Web client has a client secret, so add that too.
                  </p>
              </FieldLabel>
              <textarea
                rows={2}
                value={webRedirectUris}
                onInput={(e) => setWebRedirectUris((e.target as HTMLTextAreaElement).value)}
                placeholder={`https://lucidos.example.com${OAUTH_WEB_CALLBACK_PATH}`}
              />
              {thisPageWebUri && !thisPageListed && (
                <div class="credential-web-redirect-add">
                  <button
                    type="button"
                    class="action-btn"
                    onClick={() =>
                      setWebRedirectUris((current) =>
                        [...webRedirectUriLines(current), thisPageWebUri].join('\n'),
                      )
                    }
                  >Add this address</button>
                </div>
              )}
            </div>
            <details
              class="credential-oauth-endpoints"
              open={!hasPrefilledEndpoints || !endpointsAreKnown || repairNamedEndpoints}
            >
              <summary>
                {hasPrefilledEndpoints
                  ? 'OAuth endpoints (pre-filled, edit if needed)'
                  : 'OAuth endpoints (required)'}
              </summary>
              <div class="form-group">
                <label>Authorization URL</label>
                <input ref={authUrlRef} type="url" defaultValue={initialAuthUrl} placeholder="https://accounts.example.com/authorize" />
              </div>
              <div class="form-group">
                <label>Token URL</label>
                <input ref={tokenUrlRef} type="url" defaultValue={initialTokenUrl} placeholder="https://accounts.example.com/api/token" />
              </div>
              <div class="form-group">
                <label>Userinfo URL <span class="form-hint">(optional)</span></label>
                <input ref={userinfoUrlRef} type="url" defaultValue={initialUserinfoUrl} placeholder="https://api.example.com/v1/me" />
              </div>
              <div class="form-group">
                <FieldLabel title="Userinfo method">
                    <p>
                      Leave on GET unless the provider's userinfo endpoint refuses it.
                      Dropbox's does: <code>users/get_current_account</code> is
                      POST-only.
                    </p>
                    <p>
                      Getting this wrong costs only the account's name and email, never
                      the connection.
                    </p>
                </FieldLabel>
                <Dropdown
                  options={[
                    { value: 'GET', label: 'GET' },
                    { value: 'POST', label: 'POST' },
                  ]}
                  value={userinfoMethod}
                  onChange={setUserinfoMethod}
                />
              </div>
              <div class="form-group">
                <FieldLabel
                  title="Authorization parameters"
                  label={<>Authorization parameters <span class="form-hint">(optional)</span></>}
                >
                    <p>
                      Extra parameters added to the authorization URL, which is where a
                      provider spells "issue a refresh token" its own way.
                    </p>
                    <p>
                      Leave blank for <code>access_type=offline&amp;prompt=consent</code>.
                      Dropbox instead needs <code>token_access_type=offline</code>, and
                      without it its token expires in hours with nothing to renew it.
                    </p>
                    <p>
                      Write <code>none</code> to send neither.
                    </p>
                </FieldLabel>
                <input
                  ref={authorizeParamsRef}
                  type="text"
                  defaultValue={initialAuthorizeParams}
                  placeholder="access_type=offline&prompt=consent"
                />
              </div>
              <div class="form-group">
                <FieldLabel
                  title="Redirect URI"
                  label={<>Redirect URI <span class="form-hint">(optional)</span></>}
                >
                    <p>Register this exact URI with the provider.</p>
                    <p>
                      Leave blank for the default loopback-IP form; use{' '}
                      <code>http://localhost:14981/oauth/callback</code> only for a
                      provider that won't accept the IP literal.
                    </p>
                </FieldLabel>
                <input
                  ref={redirectUriRef}
                  type="url"
                  defaultValue={initialRedirectUri}
                  placeholder="http://127.0.0.1:14981/oauth/callback"
                />
              </div>
            </details>
          </>
        ) : isPassword ? (
          <>
            <div class="form-group">
              <label>Username</label>
              <input
                ref={usernameRef}
                type="text"
                defaultValue={initialFields.username}
                placeholder="Enter your username"
                required={!editing}
              />
            </div>
            <SecretField
              label={<label>Password</label>}
              inputRef={passwordRef}
              initialValue={initialFields.password}
              placeholder="Enter your password"
              required={!editing}
            />
          </>
        ) : (
          <SecretField
            label={<label>{getAuthLabel(selectedAuthType)}</label>}
            inputRef={valueRef}
            initialValue={initialFields.value}
            placeholder={getAuthPlaceholder(selectedAuthType)}
            required={!editing}
          />
        )}
        {editing && isSingleValue && (
          <details class="credential-oauth-endpoints">
            <summary>Advanced</summary>
            <div class="form-group">
              <label>Auth Header</label>
              <input ref={authHeaderRef} type="text" defaultValue={initialAuthHeader} placeholder="Authorization" />
            </div>
          </details>
        )}
        <div class="form-actions">
          <button type="button" class="btn-cancel" onClick={closeCredentialForm}>
            Cancel
          </button>
          <button type="submit" class="btn-save" disabled={mailServersUnseen}>
            Save
          </button>
        </div>
      </form>
    </div>
  );
}
