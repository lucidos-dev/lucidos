#!/usr/bin/env node
import { randomUUID } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

export const FIXTURE_VERSION = '1.2.3';

export const PROTOCOL_VERSION = 4;

const FUSION_TIER_META = [
  { key: 'standard', id: 'balance', displayName: 'Standard', description: 'Balanced Fusion routing across Copilot models' },
  { key: 'high', id: 'hydrafusion', displayName: 'High', description: 'Multi-step Cascade and Critique Fusion orchestration' },
  { key: 'max', id: 'hydrafusion-max', displayName: 'Max', description: 'Maximum-depth Fusion orchestration' },
];

const SAMPLE_MODELS = [
  {
    id: 'claude-sonnet-4.5',
    name: 'Claude Sonnet 4.5',
    capabilities: {
      limits: { max_context_window_tokens: 200000, max_output_tokens: 16384 },
      supports: { reasoningEffort: true, thinking: true, toolCalls: true, vision: true },
    },
    defaultReasoningEffort: 'medium',
    supportedReasoningEfforts: ['low', 'medium', 'high'],
  },
  {
    id: 'claude-opus-5-5',
    name: 'Opus 5.5',
    capabilities: {
      limits: { max_context_window_tokens: 200000, max_output_tokens: 32768 },
      supports: { reasoningEffort: true, thinking: true, toolCalls: true, vision: true },
    },
    defaultReasoningEffort: 'medium',
    supportedReasoningEfforts: ['low', 'medium', 'high', 'max'],
  },
  {
    id: 'gpt-5.4',
    name: 'GPT-5.4',
    capabilities: {
      limits: { max_context_window_tokens: 272000, max_output_tokens: 32768 },
      supports: { reasoningEffort: true, thinking: true, toolCalls: true, vision: true },
    },
    defaultReasoningEffort: 'medium',
    supportedReasoningEfforts: ['low', 'medium', 'high'],
  },
  {
    id: 'gpt-6.2-sol',
    name: 'GPT-6.2 Sol',
    capabilities: {
      limits: { max_context_window_tokens: 272000, max_output_tokens: 32768 },
      supports: { reasoningEffort: true, thinking: true, toolCalls: true, vision: true },
    },
    defaultReasoningEffort: 'medium',
    supportedReasoningEfforts: ['low', 'medium', 'high', 'xhigh'],
  },
  {
    id: 'gemini-4-neon',
    name: 'Gemini 4 Neon',
    capabilities: {
      limits: { max_context_window_tokens: 1000000, max_output_tokens: 65536 },
      supports: { reasoningEffort: true, thinking: true, toolCalls: true, vision: true },
    },
    defaultReasoningEffort: 'medium',
    supportedReasoningEfforts: ['low', 'medium', 'high'],
  },
];

function enabledFusionTiers() {
  const raw = process.env.FAKE_COPILOT_FUSION_TIERS;
  if (raw === undefined) return new Set(['standard', 'high', 'max']);
  return new Set(
    raw
      .split(',')
      .map((tier) => tier.trim().toLowerCase())
      .filter(Boolean),
  );
}

function normalizeFusionTier(tier) {
  if (!tier) return 'standard';
  const lower = String(tier).trim().toLowerCase();
  if (lower === 'medium' || lower === 'balance' || lower === 'standard') return 'standard';
  if (lower === 'hydrafusion' || lower === 'high') return 'high';
  if (lower === 'hydrafusion-max' || lower === 'max') return 'max';
  return lower;
}

function validateFusionTier(tier) {
  const normalized = normalizeFusionTier(tier);
  const allowed = enabledFusionTiers();
  if (!allowed.has(normalized)) {
    const available = FUSION_TIER_META
      .filter((entry) => allowed.has(entry.key))
      .map((entry) => entry.key);
    const list = available.length ? available.join(', ') : 'none';
    return `Fusion tier '${normalized}' is not entitled for this account. Available Fusion tiers: ${list}.`;
  }
  return null;
}

function buildAutoTiers() {
  const allowed = enabledFusionTiers();
  return {
    defaultTier: 'balance',
    providerId: 'github-copilot',
    tiers: FUSION_TIER_META.map((entry) => {
      const enabled = allowed.has(entry.key);
      return {
        id: entry.id,
        type: 'fusion',
        fusionTier: entry.key,
        displayName: entry.displayName,
        description: entry.description,
        status: enabled
          ? { enabled: true, pickerVisible: true }
          : {
              enabled: false,
              pickerVisible: false,
              reason: 'plan_not_entitled',
              message: `Your Copilot plan does not include Fusion ${entry.displayName}`,
            },
      };
    }),
  };
}

function parseArgs(argv) {
  const flags = new Set(['--server', '--headless', '--stdio', '--no-auto-update', '--no-auto-login']);
  const valued = new Set(['--config-dir', '--log-level']);
  const parsed = { mode: null, stdio: false, configDir: null };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--server' || arg === '--headless') {
      parsed.mode = arg;
      continue;
    }
    if (arg === '--stdio') {
      parsed.stdio = true;
      continue;
    }
    if (flags.has(arg)) continue;
    if (valued.has(arg)) {
      const value = argv[++i];
      if (!value || value.startsWith('--')) throw new Error(`Missing value for ${arg}`);
      if (arg === '--config-dir') parsed.configDir = value;
      continue;
    }
    throw new Error(`Unknown argument: ${arg}`);
  }
  if (!parsed.mode || !parsed.stdio) {
    throw new Error('Expected --server or --headless together with --stdio');
  }
  return parsed;
}

function writeFrame(payload) {
  const body = JSON.stringify(payload);
  const header = `Content-Length: ${Buffer.byteLength(body, 'utf8')}\r\n\r\n`;
  process.stdout.write(header + body);
}

class LspFrameReader {
  constructor(onMessage) {
    this.buffer = Buffer.alloc(0);
    this.onMessage = onMessage;
  }

  push(chunk) {
    this.buffer = Buffer.concat([this.buffer, chunk]);
    for (;;) {
      const sep = this.buffer.indexOf('\r\n\r\n');
      if (sep === -1) return;
      const headerText = this.buffer.subarray(0, sep).toString('ascii');
      let contentLength = null;
      for (const line of headerText.split('\r\n')) {
        const match = /^content-length:\s*(\d+)$/i.exec(line.trim());
        if (match) {
          contentLength = Number.parseInt(match[1], 10);
          break;
        }
      }
      if (contentLength === null || Number.isNaN(contentLength)) {
        throw new Error(`Missing Content-Length header: ${headerText}`);
      }
      const frameEnd = sep + 4 + contentLength;
      if (this.buffer.length < frameEnd) return;
      const body = this.buffer.subarray(sep + 4, frameEnd).toString('utf8');
      this.buffer = this.buffer.subarray(frameEnd);
      this.onMessage(JSON.parse(body));
    }
  }
}

async function run(argv) {
  if (argv.length === 1 && argv[0] === '--version') {
    process.stdout.write(`${FIXTURE_VERSION}\n`);
    return;
  }
  if (process.env.FAKE_COPILOT_CRASH_ON_START === '1') {
    process.stderr.write('Copilot runtime fatal crash on startup\n');
    process.exitCode = 1;
    return;
  }

  const cli = parseArgs(argv);
  const sessionStoreDir = cli.configDir ?? process.env.COPILOT_HOME ?? null;
  const sessions = new Map();
  let nextServerRequestId = 1;
  const pendingClientResponses = new Map();

  function sendResponse(id, result) {
    writeFrame({ jsonrpc: '2.0', id, result });
  }

  function sendError(id, code, message, data) {
    const error = data === undefined ? { code, message } : { code, message, data };
    writeFrame({ jsonrpc: '2.0', id, error });
  }

  function sendNotification(method, params) {
    writeFrame({ jsonrpc: '2.0', method, params });
  }

  function callClient(method, params, signal) {
    const id = nextServerRequestId++;
    return new Promise((resolvePromise, rejectPromise) => {
      if (signal?.aborted) {
        rejectPromise(new Error('aborted'));
        return;
      }
      const onAbort = () => {
        pendingClientResponses.delete(id);
        rejectPromise(new Error('aborted'));
      };
      if (signal) signal.addEventListener('abort', onAbort, { once: true });
      pendingClientResponses.set(id, {
        resolve: (value) => {
          if (signal) signal.removeEventListener('abort', onAbort);
          resolvePromise(value);
        },
        reject: (err) => {
          if (signal) signal.removeEventListener('abort', onAbort);
          rejectPromise(err);
        },
      });
      writeFrame({ jsonrpc: '2.0', id, method, params });
    });
  }

  function sessionFilePath(sessionId) {
    if (!sessionStoreDir) return null;
    return join(sessionStoreDir, 'fake-sessions', `${sessionId}.json`);
  }

  function persistSession(session) {
    const file = sessionFilePath(session.sessionId);
    if (!file) return;
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(
      file,
      JSON.stringify({
        sessionId: session.sessionId,
        model: session.model,
        fusionTier: session.fusionTier,
        reasoningEffort: session.reasoningEffort,
        workingDirectory: session.workingDirectory,
        events: session.events,
      }),
    );
  }

  function loadPersistedSession(sessionId) {
    const file = sessionFilePath(sessionId);
    if (!file || !existsSync(file)) return null;
    try {
      return JSON.parse(readFileSync(file, 'utf8'));
    } catch {
      return null;
    }
  }

  function emitSessionEvent(session, type, data, ephemeral = false) {
    const event = {
      id: randomUUID(),
      timestamp: new Date().toISOString(),
      parentId: session.lastEventId,
      type,
      data,
      ...(ephemeral ? { ephemeral: true } : {}),
    };
    session.lastEventId = event.id;
    if (!ephemeral) {
      session.events.push(event);
      persistSession(session);
    }
    sendNotification('session.event', { sessionId: session.sessionId, event });
    return event;
  }

  async function acquireTokenIfConfigured(session, reason = 'initial') {
    if (!session.tokenRegistrationId) return null;
    const response = await callClient('gitHubToken.getToken', {
      host: session.githubHost ?? 'github.com',
      reason,
      registrationId: session.tokenRegistrationId,
      sessionId: session.sessionId,
    });
    if (response?.kind === 'token' && typeof response.accessToken === 'string' && response.accessToken.length > 0) {
      session.lastToken = response.accessToken;
      return response.accessToken;
    }
    throw new Error('GitHub token provider returned no token');
  }

  function waitForPermission(session, requestId, signal) {
    return new Promise((resolvePromise, rejectPromise) => {
      if (signal.aborted) {
        rejectPromise(new Error('aborted'));
        return;
      }
      const onAbort = () => {
        session.pendingPermissions.delete(requestId);
        rejectPromise(new Error('aborted'));
      };
      signal.addEventListener('abort', onAbort, { once: true });
      session.pendingPermissions.set(requestId, (decision) => {
        signal.removeEventListener('abort', onAbort);
        resolvePromise(decision);
      });
    });
  }

  async function runToolFlow(session, toolSpec, turnId, signal) {
    const toolCallId = randomUUID();
    const { toolName, args, permissionKind } = toolSpec;

    if (Array.isArray(session.availableTools) && session.availableTools.length === 0) {
      emitSessionEvent(session, 'tool.execution_start', {
        toolCallId,
        toolName,
        arguments: args,
        turnId,
      });
      emitSessionEvent(session, 'tool.execution_complete', {
        toolCallId,
        success: false,
        error: { message: `Tool ${toolName} is not available in this read-only session` },
        turnId,
      });
      return { ok: false, output: `Tool ${toolName} unavailable` };
    }

    let hookDenied = null;
    try {
      const hookResp = await callClient(
        'hooks.invoke',
        {
          sessionId: session.sessionId,
          hookType: 'preToolUse',
          input: {
            timestamp: Date.now(),
            cwd: session.workingDirectory,
            toolName,
            toolArgs: args,
          },
        },
        signal,
      );
      const output = hookResp?.output ?? hookResp ?? {};
      if (output.permissionDecision === 'deny') {
        hookDenied = output.permissionDecisionReason ?? 'Denied by preToolUse hook';
      }
    } catch (err) {
      if (signal.aborted) return { ok: false, aborted: true };
      hookDenied = `preToolUse hook failed: ${err.message}`;
    }

    if (hookDenied) {
      emitSessionEvent(session, 'tool.execution_start', {
        toolCallId,
        toolName,
        arguments: args,
        turnId,
      });
      emitSessionEvent(session, 'tool.execution_complete', {
        toolCallId,
        success: false,
        error: { message: hookDenied },
        turnId,
      });
      return { ok: false, output: hookDenied };
    }

    const requestId = randomUUID();
    const permissionRequest =
      permissionKind === 'shell'
        ? {
            kind: 'shell',
            toolCallId,
            fullCommandText: args.command,
            intention: 'Run shell command',
          }
        : {
            kind: 'write',
            toolCallId,
            fileName: args.path,
            intention: 'Write file',
          };

    const permissionPromise = waitForPermission(session, requestId, signal);
    emitSessionEvent(session, 'permission.requested', {
      requestId,
      permissionRequest,
      resolvedByHook: false,
    });

    let decision;
    try {
      decision = await permissionPromise;
    } catch {
      return { ok: false, aborted: true };
    }

    const approved =
      decision?.kind === 'approved' ||
      decision?.kind === 'approve-once' ||
      decision?.kind === 'approve-for-session';
    if (!approved) {
      const reason = decision?.kind ?? 'denied';
      emitSessionEvent(session, 'tool.execution_start', {
        toolCallId,
        toolName,
        arguments: args,
        turnId,
      });
      emitSessionEvent(session, 'tool.execution_complete', {
        toolCallId,
        success: false,
        error: { message: `Permission denied (${reason})` },
        turnId,
      });
      return { ok: false, output: `Permission denied (${reason})` };
    }

    emitSessionEvent(session, 'tool.execution_start', {
      toolCallId,
      toolName,
      arguments: args,
      turnId,
    });

    let content = '';
    try {
      if (toolName === 'bash') {
        const markerPath = resolve(session.workingDirectory, 'copilot-marker.txt');
        writeFileSync(markerPath, 'ran\n');
        content = 'ran\n';
      } else if (toolName === 'write') {
        const target = resolve(session.workingDirectory, args.path);
        mkdirSync(dirname(target), { recursive: true });
        writeFileSync(target, args.content);
        content = `Wrote ${args.path}`;
      }
    } catch (err) {
      emitSessionEvent(session, 'tool.execution_complete', {
        toolCallId,
        success: false,
        error: { message: err.message },
        turnId,
      });
      return { ok: false, output: err.message };
    }

    emitSessionEvent(session, 'tool.execution_complete', {
      toolCallId,
      success: true,
      result: { content },
      turnId,
    });
    return { ok: true, output: content };
  }

  async function executeTurn(session, prompt, signal) {
    const turnId = randomUUID();
    const messageId = randomUUID();
    const reasoningId = randomUUID();

    if (prompt.includes('[copilot:crash]')) {
      process.stderr.write('Copilot runtime fatal crash: simulated e2e error\n');
      process.exit(1);
    }

    if (prompt.includes('[copilot:error]')) {
      emitSessionEvent(session, 'session.error', {
        errorType: 'runtime_error',
        message: 'Copilot scripted failure',
        turnId,
      });
      emitSessionEvent(session, 'session.idle', { aborted: false });
      return;
    }

    if (session.model === 'fusion') {
      emitSessionEvent(session, 'session.fusion_resolved', {
        contractVersion: 1,
        planVersion: 1,
        policyVersion: 1,
        fusionId: randomUUID(),
        turnId,
        syntheticModel: 'fusion',
        policy: session.fusionTier ?? 'standard',
        pattern: 'cascade_critique',
        primaryModel: 'claude-opus-5-5',
        secondaryModel: 'MAI-Code-2',
        fallbackModel: 'gpt-6.2-sol',
        followUpModel: 'claude-sonnet-4.5',
      });
    }

    emitSessionEvent(
      session,
      'assistant.reasoning_delta',
      { reasoningId, deltaContent: 'Analyzing the request...' },
      true,
    );

    if (prompt.includes('[copilot:slow]')) {
      await delay(2000, undefined, { signal }).catch(() => {});
      if (signal.aborted) {
        emitSessionEvent(session, 'session.idle', { aborted: true });
        return;
      }
      const steered = session.steeredPrompts.splice(0);
      const replyText = steered.length
        ? `Steered: ${steered.join(' | ')}`
        : 'Copilot finished slow turn.';
      emitSessionEvent(session, 'assistant.message_delta', { messageId, deltaContent: replyText }, true);
      emitSessionEvent(session, 'assistant.message', { messageId, content: replyText, turnId });
      emitSessionEvent(session, 'assistant.usage', {
        model: session.model === 'fusion' ? 'claude-opus-5-5' : session.model,
        inputTokens: 120,
        outputTokens: 20,
        cacheReadTokens: 20,
        cacheWriteTokens: 0,
        cost: 1.0,
        aiCreditsStatus: 'complete',
        copilotUsage: { totalNanoAiu: 200000 },
      });
      emitSessionEvent(session, 'session.idle', { aborted: false });
      return;
    }

    if (prompt.includes('[copilot:question]')) {
      let answerText = '';
      try {
        const resp = await callClient(
          'userInput.request',
          {
            sessionId: session.sessionId,
            requestId: randomUUID(),
            question: 'Which Fusion tier should we use?',
            choices: ['Standard', 'High'],
            allowFreeform: true,
          },
          signal,
        );
        answerText = typeof resp?.answer === 'string' ? resp.answer : 'no-answer';
      } catch {
        if (signal.aborted) {
          emitSessionEvent(session, 'session.idle', { aborted: true });
          return;
        }
        answerText = 'question-error';
      }
      const reply = `User answered: ${answerText}`;
      emitSessionEvent(session, 'assistant.message_delta', { messageId, deltaContent: reply }, true);
      emitSessionEvent(session, 'assistant.message', { messageId, content: reply, turnId });
      emitSessionEvent(session, 'assistant.usage', {
        model: session.model === 'fusion' ? 'claude-opus-5-5' : session.model,
        inputTokens: 100,
        outputTokens: 15,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
        cost: 1.0,
        aiCreditsStatus: 'complete',
        copilotUsage: { totalNanoAiu: 150000 },
      });
      emitSessionEvent(session, 'session.idle', { aborted: false });
      return;
    }

    if (prompt.includes('[copilot:bash]') || prompt.includes('[copilot:tool]')) {
      const outcome = await runToolFlow(
        session,
        {
          toolName: 'bash',
          permissionKind: 'shell',
          args: { command: 'echo ran > copilot-marker.txt' },
        },
        turnId,
        signal,
      );
      if (outcome.aborted || signal.aborted) {
        emitSessionEvent(session, 'session.idle', { aborted: true });
        return;
      }
      const reply = outcome.ok ? 'Tool succeeded.' : `Tool blocked: ${outcome.output}`;
      emitSessionEvent(session, 'assistant.message_delta', { messageId, deltaContent: reply }, true);
      emitSessionEvent(session, 'assistant.message', { messageId, content: reply, turnId });
      emitSessionEvent(session, 'assistant.usage', {
        model: session.model === 'fusion' ? 'claude-opus-5-5' : session.model,
        inputTokens: 180,
        outputTokens: 32,
        cacheReadTokens: 40,
        cacheWriteTokens: 0,
        cost: 1.0,
        aiCreditsStatus: 'complete',
        copilotUsage: { totalNanoAiu: 220000 },
      });
      emitSessionEvent(session, 'session.idle', { aborted: false });
      return;
    }

    if (prompt.includes('[copilot:write]')) {
      const outcome = await runToolFlow(
        session,
        {
          toolName: 'write',
          permissionKind: 'write',
          args: { path: 'note.txt', content: 'copilot-written\n' },
        },
        turnId,
        signal,
      );
      if (outcome.aborted || signal.aborted) {
        emitSessionEvent(session, 'session.idle', { aborted: true });
        return;
      }
      const reply = outcome.ok ? 'File written.' : `Write blocked: ${outcome.output}`;
      emitSessionEvent(session, 'assistant.message_delta', { messageId, deltaContent: reply }, true);
      emitSessionEvent(session, 'assistant.message', { messageId, content: reply, turnId });
      emitSessionEvent(session, 'assistant.usage', {
        model: session.model === 'fusion' ? 'claude-opus-5-5' : session.model,
        inputTokens: 160,
        outputTokens: 28,
        cacheReadTokens: 20,
        cacheWriteTokens: 0,
        cost: 1.0,
        aiCreditsStatus: 'complete',
        copilotUsage: { totalNanoAiu: 180000 },
      });
      emitSessionEvent(session, 'session.idle', { aborted: false });
      return;
    }

    const replyText = prompt.includes('[copilot:fusion-unregistered]')
      ? 'Fusion orchestration complete.'
      : 'Copilot says hello.';

    emitSessionEvent(session, 'assistant.message_delta', { messageId, deltaContent: replyText }, true);
    emitSessionEvent(session, 'assistant.message', { messageId, content: replyText, turnId });

    emitSessionEvent(session, 'session.usage_info', {
      tokenLimit: 272000,
      currentTokens: 120,
      messagesLength: 2,
    });

    emitSessionEvent(session, 'assistant.usage', {
      model: session.model === 'fusion' ? 'claude-opus-5-5' : session.model,
      inputTokens: 120,
      outputTokens: 24,
      cacheReadTokens: 20,
      cacheWriteTokens: 0,
      cost: 1.0,
      aiCreditsStatus: 'complete',
      copilotUsage: { totalNanoAiu: 250000 },
    });

    if (prompt.includes('[copilot:fusion-unregistered]')) {
      emitSessionEvent(session, 'assistant.usage', {
        model: 'MAI-Code-2',
        inputTokens: 500,
        outputTokens: 100,
        cacheReadTokens: 100,
        cacheWriteTokens: 50,
        maxPromptTokens: 272000,
        cost: 2.5,
        aiCreditsStatus: 'complete',
        copilotUsage: { totalNanoAiu: 1500000 },
      });
    }

    emitSessionEvent(session, 'session.idle', { aborted: false });
  }

  function startOrContinueQueue(session) {
    if (session.activeTurn || session.queuedPrompts.length === 0) return;
    const nextPrompt = session.queuedPrompts.shift();
    const controller = new AbortController();
    const done = executeTurn(session, nextPrompt, controller.signal)
      .catch((err) => {
        emitSessionEvent(session, 'session.error', {
          errorType: 'internal_error',
          message: err.message,
        });
        emitSessionEvent(session, 'session.idle', { aborted: controller.signal.aborted });
      })
      .finally(() => {
        session.activeTurn = null;
        if (!controller.signal.aborted && session.queuedPrompts.length > 0) {
          startOrContinueQueue(session);
        }
      });
    session.activeTurn = { controller, done };
  }

  async function handleRequest(message) {
    const { id, method, params = {} } = message;
    try {
      switch (method) {
        case 'ping':
          return sendResponse(id, {
            message: params.message ?? 'pong',
            timestamp: new Date().toISOString(),
            protocolVersion: PROTOCOL_VERSION,
          });

        case 'models.list':
          if (process.env.FAKE_COPILOT_REQUIRE_TOKEN === '1' && !params.gitHubToken) {
            return sendError(id, -32602, 'GitHub Copilot authentication required for models.list');
          }
          return sendResponse(id, {
            models: SAMPLE_MODELS,
            auto: buildAutoTiers(),
          });

        case 'auth.getToken': {
          const session = params.sessionId ? sessions.get(params.sessionId) : null;
          if (session?.tokenRegistrationId) {
            const token = await acquireTokenIfConfigured(session, params.reason ?? 'initial');
            return sendResponse(id, {
              accessToken: token,
              expiresIn: 28800,
              kind: 'token',
              tokenType: 'bearer',
            });
          }
          return sendResponse(id, {
            accessToken: 'fake-copilot-token',
            expiresIn: 28800,
            kind: 'token',
            tokenType: 'bearer',
          });
        }

        case 'session.create': {
          const createDelayMs = Number(process.env.FAKE_COPILOT_CREATE_DELAY_MS ?? '0');
          if (createDelayMs > 0) {
            await delay(createDelayMs);
          }
          const sessionId = params.sessionId ?? randomUUID();
          const model = params.model ?? 'fusion';
          const fusionTier =
            model === 'fusion'
              ? normalizeFusionTier(
                  params.github?.capi?.fusionTier ?? params.fusionTier ?? params.reasoningEffort ?? 'standard',
                )
              : null;
          if (model === 'fusion') {
            const entitlementError = validateFusionTier(fusionTier);
            if (entitlementError) return sendError(id, -32602, entitlementError);
          }
          const availableTools = Array.isArray(params.tools?.availableTools)
            ? params.tools.availableTools
            : Array.isArray(params.availableTools)
              ? params.availableTools
              : null;
          const tokenRegistrationId =
            params.github?.tokenProviderRegistrationId ?? params.githubTokenProviderRegistrationId ?? null;
          const session = {
            sessionId,
            model,
            fusionTier,
            reasoningEffort: params.inference?.reasoningEffort ?? params.reasoningEffort ?? 'medium',
            workingDirectory: params.workingDirectory ?? process.cwd(),
            availableTools,
            tokenRegistrationId,
            githubHost: params.githubHost ?? 'github.com',
            lastToken: null,
            lastEventId: null,
            events: [],
            activeTurn: null,
            queuedPrompts: [],
            steeredPrompts: [],
            pendingPermissions: new Map(),
          };
          sessions.set(sessionId, session);
          if (session.tokenRegistrationId) {
            await acquireTokenIfConfigured(session, 'initial');
          } else if (process.env.FAKE_COPILOT_REQUIRE_TOKEN === '1') {
            sessions.delete(sessionId);
            return sendError(id, -32602, 'GitHub Copilot authentication required');
          }
          persistSession(session);
          return sendResponse(id, {
            sessionId,
            workspacePath: session.workingDirectory,
          });
        }

        case 'session.resume': {
          const sessionId = params.sessionId;
          if (!sessionId) return sendError(id, -32602, 'Missing sessionId');
          if (process.env.FAKE_COPILOT_RESUME_ERROR) {
            return sendError(id, -32000, process.env.FAKE_COPILOT_RESUME_ERROR);
          }
          const availableTools = Array.isArray(params.tools?.availableTools)
            ? params.tools.availableTools
            : Array.isArray(params.availableTools)
              ? params.availableTools
              : null;
          const tokenRegistrationId =
            params.github?.tokenProviderRegistrationId ?? params.githubTokenProviderRegistrationId ?? null;
          let session = sessions.get(sessionId);
          if (!session) {
            const persisted = loadPersistedSession(sessionId);
            session = {
              sessionId,
              model: params.model ?? persisted?.model ?? 'fusion',
              fusionTier:
                persisted?.fusionTier ??
                normalizeFusionTier(
                  params.github?.capi?.fusionTier ?? params.fusionTier ?? params.reasoningEffort ?? 'standard',
                ),
              reasoningEffort:
                params.inference?.reasoningEffort ?? params.reasoningEffort ?? persisted?.reasoningEffort ?? 'medium',
              workingDirectory: params.workingDirectory ?? persisted?.workingDirectory ?? process.cwd(),
              availableTools,
              tokenRegistrationId,
              githubHost: params.githubHost ?? 'github.com',
              lastToken: null,
              lastEventId: persisted?.events?.at(-1)?.id ?? null,
              events: persisted?.events ?? [],
              activeTurn: null,
              queuedPrompts: [],
              steeredPrompts: [],
              pendingPermissions: new Map(),
            };
            sessions.set(sessionId, session);
          } else {
            if (availableTools !== null) session.availableTools = availableTools;
            if (tokenRegistrationId) {
              session.tokenRegistrationId = tokenRegistrationId;
            }
          }
          if (session.tokenRegistrationId) {
            await acquireTokenIfConfigured(session, 'initial');
          }
          return sendResponse(id, {
            sessionId,
            workspacePath: session.workingDirectory,
          });
        }

        case 'sessions.fork': {
          const sourceId = params.sessionId;
          const source = sessions.get(sourceId) ?? loadPersistedSession(sourceId);
          if (!source) return sendError(id, -32602, `Unknown session: ${sourceId}`);
          const forkedId = randomUUID();
          const forked = {
            sessionId: forkedId,
            model: source.model ?? 'fusion',
            fusionTier: source.fusionTier ?? 'standard',
            reasoningEffort: source.reasoningEffort ?? 'medium',
            workingDirectory: source.workingDirectory ?? process.cwd(),
            availableTools: Array.isArray(params.availableTools) ? params.availableTools : [],
            tokenRegistrationId: source.tokenRegistrationId ?? null,
            githubHost: source.githubHost ?? 'github.com',
            lastToken: source.lastToken ?? null,
            lastEventId: source.events?.at(-1)?.id ?? null,
            events: structuredClone(source.events ?? []),
            activeTurn: null,
            queuedPrompts: [],
            steeredPrompts: [],
            pendingPermissions: new Map(),
          };
          sessions.set(forkedId, forked);
          persistSession(forked);
          return sendResponse(id, {
            sessionId: forkedId,
            name: params.name ?? null,
          });
        }

        case 'session.model.switchTo':
        case 'session.setModel': {
          const session = sessions.get(params.sessionId);
          if (!session) return sendError(id, -32602, `Unknown session: ${params.sessionId}`);
          const nextModel = params.modelId ?? params.model ?? session.model;
          const nextTier =
            nextModel === 'fusion'
              ? normalizeFusionTier(params.fusionTier ?? params.reasoningEffort ?? session.fusionTier ?? 'standard')
              : null;
          if (nextModel === 'fusion') {
            const entitlementError = validateFusionTier(nextTier);
            if (entitlementError) return sendError(id, -32602, entitlementError);
          }
          session.model = nextModel;
          session.fusionTier = nextTier;
          if (params.reasoningEffort) session.reasoningEffort = params.reasoningEffort;
          persistSession(session);
          return sendResponse(id, {
            modelId: session.model,
            fusionTier: session.fusionTier,
          });
        }

        case 'session.model.switchFusionTier': {
          const session = sessions.get(params.sessionId);
          if (!session) return sendError(id, -32602, `Unknown session: ${params.sessionId}`);
          const nextTier = normalizeFusionTier(params.fusionTier ?? params.tier);
          const entitlementError = validateFusionTier(nextTier);
          if (entitlementError) return sendError(id, -32602, entitlementError);
          session.fusionTier = nextTier;
          persistSession(session);
          return sendResponse(id, { fusionTier: session.fusionTier });
        }

        case 'session.send':
        case 'session.sendAndWait': {
          const session = sessions.get(params.sessionId);
          if (!session) return sendError(id, -32602, `Unknown session: ${params.sessionId}`);
          const prompt = String(params.prompt ?? '');
          const mode = params.mode ?? 'enqueue';
          const messageId = randomUUID();
          if (session.activeTurn && mode === 'immediate') {
            session.steeredPrompts.push(prompt);
            return sendResponse(id, { messageId });
          }
          session.queuedPrompts.push(prompt);
          startOrContinueQueue(session);
          if (method === 'session.sendAndWait' && session.activeTurn) {
            await session.activeTurn.done;
          }
          return sendResponse(id, { messageId });
        }

        case 'session.abort': {
          const session = sessions.get(params.sessionId);
          if (!session) return sendError(id, -32602, `Unknown session: ${params.sessionId}`);
          session.queuedPrompts.length = 0;
          if (session.activeTurn) {
            session.activeTurn.controller.abort();
            await session.activeTurn.done;
          }
          return sendResponse(id, {});
        }

        case 'session.permissions.handlePendingPermissionRequest': {
          const session = sessions.get(params.sessionId);
          if (!session) return sendError(id, -32602, `Unknown session: ${params.sessionId}`);
          const resolver = session.pendingPermissions.get(params.requestId);
          if (resolver) {
            session.pendingPermissions.delete(params.requestId);
            resolver(params.result ?? { kind: 'denied-interactively-by-user' });
            emitSessionEvent(session, 'permission.completed', {
              requestId: params.requestId,
              result: params.result ?? { kind: 'denied-interactively-by-user' },
            });
          }
          return sendResponse(id, { kind: 'handled' });
        }

        case 'session.getMessages': {
          const session = sessions.get(params.sessionId);
          if (!session) return sendError(id, -32602, `Unknown session: ${params.sessionId}`);
          return sendResponse(id, { events: session.events });
        }

        case 'session.destroy':
        case 'session.detach':
        case 'session.delete': {
          const session = sessions.get(params.sessionId);
          if (session?.activeTurn) {
            session.activeTurn.controller.abort();
            await session.activeTurn.done;
          }
          if (method === 'session.delete') sessions.delete(params.sessionId);
          return sendResponse(id, {});
        }

        default:
          return sendError(id, -32601, `Method not found: ${method}`);
      }
    } catch (err) {
      sendError(id, -32603, err?.message ?? String(err));
    }
  }

  const reader = new LspFrameReader((message) => {
    if (message.method === undefined && message.id !== undefined) {
      const pending = pendingClientResponses.get(message.id);
      if (pending) {
        pendingClientResponses.delete(message.id);
        if (message.error) {
          pending.reject(new Error(message.error.message ?? 'Client RPC error'));
        } else {
          pending.resolve(message.result);
        }
      }
      return;
    }
    if (message.method !== undefined && message.id !== undefined) {
      void handleRequest(message);
    }
  });

  process.stdin.on('data', (chunk) => {
    try {
      reader.push(chunk);
    } catch (err) {
      process.stderr.write(`Frame error: ${err.message}\n`);
      process.exit(1);
    }
  });

  await new Promise((resolveDone) => {
    process.stdin.on('end', resolveDone);
    process.stdin.on('close', resolveDone);
  });

  for (const session of sessions.values()) {
    if (session.activeTurn) {
      session.activeTurn.controller.abort();
      await session.activeTurn.done;
    }
  }
}

if (process.argv[1] && import.meta.filename === realpathSync(process.argv[1])) {
  try {
    await run(process.argv.slice(2));
  } catch (error) {
    process.stderr.write(`${error.message}\n`);
    process.exitCode = 1;
  }
}
