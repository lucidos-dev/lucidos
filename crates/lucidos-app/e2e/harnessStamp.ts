
import { createHash, createHmac } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import type { BrowserContext, Page } from '@playwright/test';
import { Agent, WebSocket } from 'undici';
import { E2E_WORKSPACE } from './address';

export const HEADER_GATEWAY_STAMP = 'x-lucidos-gateway-stamp';
export const HEADER_OWNER_APPROVAL_STAMP = 'x-lucidos-owner-approval-stamp';
export const HEADER_OWNER_APPROVAL_KEY_ID = 'x-lucidos-owner-approval-key-id';

const HEADER_DEVICE_ID = 'x-lucidos-device-id';
const HEADER_APPROVAL_THREAD_ID = 'x-lucidos-approval-thread-id';
const DOMAIN = 'lucidos/gateway-stamp/v1';
const BINDING_DIGEST_DOMAIN = 'lucidos/owner-approval-binding/v1';
const HARNESS_APPROVAL_KEY_ID = 'ak_browser_e2e_harness';

export function signDeviceStamp(
  keyHex: string,
  workspaceId: string,
  deviceId: string,
  atUnix: number,
): string {
  const mac = createHmac('sha256', Buffer.from(keyHex, 'hex'));
  for (const field of [DOMAIN, 'device', String(atUnix), workspaceId, deviceId]) {
    const bytes = Buffer.from(field, 'utf8');
    mac.update(`${bytes.length}:`);
    mac.update(bytes);
  }
  return `v1.${atUnix}.${mac.digest('hex')}`;
}

function harnessKey(): { keyHex: string; workspaceId: string } | null {
  try {
    const [keyHex, workspaceId] = readFileSync(
      resolve(E2E_WORKSPACE, '.lucidos/e2e-stamp-key'),
      'utf-8',
    ).split('\n');
    return keyHex && workspaceId ? { keyHex, workspaceId } : null;
  } catch {
    return null;
  }
}

export function deviceStamp(deviceId: string): string | null {
  const key = harnessKey();
  if (!key) return null;
  return signDeviceStamp(key.keyHex, key.workspaceId, deviceId, Math.floor(Date.now() / 1000));
}

export function withDeviceStamp(headers: Record<string, string>): Record<string, string> {
  const named = Object.entries(headers).find(([k]) => k.toLowerCase() === HEADER_DEVICE_ID)?.[1];
  const signed = Object.keys(headers).some((k) => k.toLowerCase() === HEADER_GATEWAY_STAMP);
  const stamp = named && !signed ? deviceStamp(named) : null;
  return stamp ? { ...headers, [HEADER_GATEWAY_STAMP]: stamp } : headers;
}

export const KEEPS_THE_SERVICE_WORKER = { serviceWorkers: 'allow' } as const;

const LOOPBACK_TLS = new Agent({ connect: { rejectUnauthorized: false } });

export async function stampPageWebSockets(page: Page, socketUrl: RegExp): Promise<void> {
  let deviceId = '';
  page.on('request', (request) => {
    deviceId = request.headers()[HEADER_DEVICE_ID] ?? deviceId;
  });
  await page.routeWebSocket(socketUrl, (route) => {
    const stamp = deviceId ? deviceStamp(deviceId) : null;
    const headers: Record<string, string> = deviceId
      ? { [HEADER_DEVICE_ID]: deviceId, ...(stamp ? { [HEADER_GATEWAY_STAMP]: stamp } : {}) }
      : {};
    const server = new WebSocket(route.url(), { headers, dispatcher: LOOPBACK_TLS });
    server.binaryType = 'arraybuffer';
    const pending: (string | Buffer)[] = [];
    server.onopen = () => pending.splice(0).forEach((frame) => server.send(frame));
    server.onmessage = (event) =>
      route.send(typeof event.data === 'string' ? event.data : Buffer.from(event.data));
    server.onclose = (event) => route.close({ code: event.code, reason: event.reason });
    route.onMessage((frame) =>
      server.readyState === WebSocket.CONNECTING ? pending.push(frame) : server.send(frame),
    );
    route.onClose((code, reason) =>
      code === 1000 || (code !== undefined && code >= 3000 && code <= 4999)
        ? server.close(code, reason)
        : server.close(),
    );
  });
}

function approvalBindingDigest(fields: {
  cardKind: string;
  threadId: string;
  cardOrRequestId: string;
  decision: string;
  persistScope: string;
  alwaysDeny: boolean;
}): string {
  const hash = createHash('sha256');
  for (const field of [
    BINDING_DIGEST_DOMAIN,
    fields.cardKind,
    fields.threadId,
    fields.cardOrRequestId,
    fields.decision,
    fields.persistScope,
    fields.alwaysDeny ? 'true' : 'false',
  ]) {
    const bytes = Buffer.from(field, 'utf8');
    hash.update(`${bytes.length}:`);
    hash.update(bytes);
    hash.update('\n');
  }
  return hash.digest('hex');
}

function signOwnerApprovalStamp(
  keyHex: string,
  workspaceId: string,
  deviceId: string,
  approvalKeyId: string,
  bindingDigest: string,
  atUnix: number,
): string {
  const mac = createHmac('sha256', Buffer.from(keyHex, 'hex'));
  for (const field of [
    DOMAIN,
    'owner-approval',
    String(atUnix),
    workspaceId,
    deviceId,
    approvalKeyId,
    bindingDigest,
  ]) {
    const bytes = Buffer.from(field, 'utf8');
    mac.update(`${bytes.length}:`);
    mac.update(bytes);
  }
  return `v1.${atUnix}.${mac.digest('hex')}`;
}

function canonicalAnswerDecisionFromWire(answer: Record<string, unknown>): string | null {
  const kind = answer.kind;
  if (kind === 'Selected' && typeof answer.option_id === 'string') return `selected:${answer.option_id}`;
  if (kind === 'FreeText' && typeof answer.text === 'string') return `free-text:${answer.text}`;
  if (kind === 'MultiSelected' && Array.isArray(answer.option_ids)) {
    const ids = answer.option_ids.filter((v): v is string => typeof v === 'string').join(',');
    const text = typeof answer.text === 'string' ? answer.text : '';
    return `multi-selected:${ids}:${text}`;
  }
  if (kind === 'HookInput') {
    const val = typeof answer.value === 'string' ? answer.value : '';
    return `hook-input:${Boolean(answer.create)}:${val}`;
  }
  if (kind === 'Canceled') return 'canceled';
  if (kind === 'Superseded') return 'superseded';
  return null;
}

function withOwnerApprovalStamp(
  pathname: string,
  method: string,
  headers: Record<string, string>,
  postData: string | null,
): Record<string, string> {
  if (method !== 'POST' || !postData) return headers;
  if (Object.keys(headers).some((k) => k.toLowerCase() === HEADER_OWNER_APPROVAL_STAMP)) return headers;
  const deviceId = Object.entries(headers).find(([k]) => k.toLowerCase() === HEADER_DEVICE_ID)?.[1];
  const key = deviceId ? harnessKey() : null;
  if (!deviceId || !key) return headers;

  let json: Record<string, unknown>;
  try {
    json = JSON.parse(postData) as Record<string, unknown>;
  } catch {
    return headers;
  }

  const threadHeader =
    Object.entries(headers).find(([k]) => k.toLowerCase() === HEADER_APPROVAL_THREAD_ID)?.[1]?.trim() ?? '';

  let binding: Parameters<typeof approvalBindingDigest>[0] | null = null;
  const answerMatch = pathname.match(/\/api\/v1\/threads\/([^/]+)\/answer-question$/);
  if (answerMatch && typeof json.tool_use_id === 'string' && json.answer && typeof json.answer === 'object') {
    const decision = canonicalAnswerDecisionFromWire(json.answer as Record<string, unknown>);
    if (decision) {
      binding = {
        cardKind: 'answer-question',
        threadId: decodeURIComponent(answerMatch[1]),
        cardOrRequestId: json.tool_use_id,
        decision,
        persistScope: '',
        alwaysDeny: false,
      };
    }
  } else if (
    (pathname.endsWith('/api/v1/command-permission/consent') ||
      pathname.endsWith('/api/v1/mcp-permission/consent') ||
      pathname.endsWith('/api/v1/mcp/consent')) &&
    typeof json.request_id === 'string' &&
    typeof json.allowed === 'boolean'
  ) {
    const cardKind = pathname.endsWith('/api/v1/command-permission/consent')
      ? 'command-permission'
      : pathname.endsWith('/api/v1/mcp-permission/consent')
        ? 'mcp-permission'
        : 'coding-agent-permission';
    const alwaysDeny = cardKind !== 'mcp-permission' && Boolean(json.always_deny) && !json.allowed;
    binding = {
      cardKind,
      threadId: threadHeader,
      cardOrRequestId: json.request_id,
      decision: json.allowed ? 'allow' : 'deny',
      persistScope: typeof json.persist_scope === 'string' ? json.persist_scope : '',
      alwaysDeny,
    };
  }

  if (!binding) return headers;
  const digest = approvalBindingDigest(binding);
  const stamp = signOwnerApprovalStamp(
    key.keyHex,
    key.workspaceId,
    deviceId,
    HARNESS_APPROVAL_KEY_ID,
    digest,
    Math.floor(Date.now() / 1000),
  );
  return {
    ...headers,
    [HEADER_OWNER_APPROVAL_STAMP]: stamp,
    [HEADER_OWNER_APPROVAL_KEY_ID]: HARNESS_APPROVAL_KEY_ID,
  };
}

export async function stampPageRequests(context: BrowserContext): Promise<void> {
  await context.route(
    (url) => url.pathname.includes('/api/v1/'),
    async (route) => {
      const request = route.request();
      const headers = request.headers();
      const withDevice = withDeviceStamp(headers);
      const pathname = new URL(request.url()).pathname;
      const stamped = withOwnerApprovalStamp(pathname, request.method(), withDevice, request.postData());
      await (stamped === headers ? route.fallback() : route.fallback({ headers: stamped }));
    },
  );
}
