import { parseMcpToolName } from '../../utils/mcpToolName';

function describeRun(text: string): string {
  for (const line of text.split('\n')) {
    const trimmed = line.trim();
    if (trimmed) return trimmed.length > 60 ? `Run ${trimmed.slice(0, 57)}...` : `Run ${trimmed}`;
  }
  return 'Run command';
}

function basename(p: string): string {
  return p.split('/').pop() || p;
}

function dirBasename(p: string): string {
  const trimmed = p.replace(/\/+$/, '');
  return trimmed ? basename(trimmed) : '/';
}

const FILE_PATH_KEYS = ['file_path', 'path', 'filePath', 'target_file', 'fileName'] as const;
const COMMAND_KEYS = ['command', 'cmd', 'fullCommandText'] as const;
const PATCH_BODY_KEYS = ['patch', 'input', 'diff', 'content'] as const;
const DIR_PATH_KEYS = ['path', 'file_path', 'filePath', 'dir', 'directory'] as const;

function firstNonEmptyString(a: Record<string, unknown>, keys: readonly string[]): string | undefined {
  for (const k of keys) {
    const v = a[k];
    if (typeof v === 'string' && v.trim().length > 0) return v;
  }
  return undefined;
}

function filePathArg(a: Record<string, unknown>): string | undefined {
  return firstNonEmptyString(a, FILE_PATH_KEYS);
}

function commandArg(a: Record<string, unknown>): string | undefined {
  return firstNonEmptyString(a, COMMAND_KEYS);
}

function stripDiffPathPrefix(candidate: string, prefix: string): string | undefined {
  const unquoted = candidate.startsWith('"') && candidate.endsWith('"') && candidate.length >= 2
    ? candidate.slice(1, -1)
    : candidate;
  return unquoted.startsWith(prefix) ? unquoted.slice(prefix.length) : undefined;
}

function patchFileChanges(args: unknown): { verb: string; path: string }[] {
  const fields = args as Record<string, unknown> | null | undefined;
  const bodies = typeof args === 'string' ? [args] : PATCH_BODY_KEYS.map(key => fields?.[key]);
  const changes: { verb: string; path: string }[] = [];
  for (const body of bodies) {
    if (typeof body !== 'string') continue;
    let pendingOld: string | undefined;
    for (const rawLine of body.split('\n')) {
      const line = rawLine.replace(/\r$/, '');
      if (line.startsWith('--- ')) {
        const candidate = line.slice(4).split('\t')[0] ?? '';
        pendingOld = (candidate === '/dev/null' || stripDiffPathPrefix(candidate, 'a/') !== undefined)
          ? candidate
          : undefined;
        continue;
      }
      let verb: string | undefined;
      let path: string | undefined;
      if (line.startsWith('+++ ')) {
        const candidate = line.slice(4).split('\t')[0] ?? '';
        const old = pendingOld;
        pendingOld = undefined;
        const addedPath = old === '/dev/null' ? stripDiffPathPrefix(candidate, 'b/') : undefined;
        const deletedPath = old && candidate === '/dev/null' ? stripDiffPathPrefix(old, 'a/') : undefined;
        const editedPath = stripDiffPathPrefix(candidate, 'b/');
        if (addedPath !== undefined) {
          verb = 'Write';
          path = addedPath;
        } else if (deletedPath !== undefined) {
          verb = 'Delete';
          path = deletedPath;
        } else if (editedPath !== undefined) {
          verb = 'Edit';
          path = editedPath;
        }
      } else {
        pendingOld = undefined;
        if (line.startsWith('*** Add File: ')) {
          verb = 'Write';
          path = line.slice('*** Add File: '.length);
        } else if (line.startsWith('*** Update File: ')) {
          verb = 'Edit';
          path = line.slice('*** Update File: '.length);
        } else if (line.startsWith('*** Delete File: ')) {
          verb = 'Delete';
          path = line.slice('*** Delete File: '.length);
        }
      }
      if (verb && path && path !== '/dev/null') {
        changes.push({ verb, path });
      }
    }
  }
  return changes;
}

function formatFileChangesLabel(changes: { verb: string; path: string }[], fallback: string): string {
  if (changes.length === 0) return fallback;
  const verb = changes.every(c => c.verb === changes[0].verb)
    ? changes[0].verb
    : DEFAULT_CODEX_CHANGE_VERB;
  if (changes.length === 1) {
    return changes[0].path ? `${verb} ${basename(changes[0].path)}` : `${verb} 1 file`;
  }
  return `${verb} ${changes.length} files`;
}

export const WRAPPER_SHELLS: ReadonlySet<string> = new Set(['sh', 'bash', 'zsh', 'dash', 'ksh', 'ash', 'fish']);

export function shellScriptBody(cmd: string): string {
  const wrapper = /^\s*(\S+)\s+-([A-Za-z]+)\s+([\s\S]*)$/.exec(cmd);
  if (!wrapper) return cmd;
  const [, shell, letters, rest] = wrapper;
  if (!WRAPPER_SHELLS.has(basename(shell)) || !letters.includes('c')) return cmd;
  const script = rest.trim();
  const quote = script[0];
  if (quote === "'" || quote === '"') return unquoteShellWord(script, quote) ?? cmd;
  return script && !/\s/.test(script) ? script : cmd;
}

function unquoteShellWord(s: string, quote: string): string | null {
  let unescaped = '';
  let chunkStart = 1;
  let i = 1;
  while (i < s.length) {
    if (s[i] === quote) {
      if (quote === "'" && s.startsWith("'\\''", i)) {
        unescaped += `${s.slice(chunkStart, i)}'`;
        i += 4;
        chunkStart = i;
        continue;
      }
      if (i + 1 !== s.length) return null;
      return unescaped + s.slice(chunkStart, i);
    }
    if (quote === '"' && s[i] === '\\' && i + 1 < s.length && '"\\$`\n'.includes(s[i + 1])) {
      unescaped += s.slice(chunkStart, i) + (s[i + 1] === '\n' ? '' : s[i + 1]);
      i += 2;
      chunkStart = i;
      continue;
    }
    i += 1;
  }
  return null;
}

export function changeKindName(kind: unknown): string {
  if (typeof kind === 'string') return kind;
  if (kind && typeof kind === 'object' && typeof (kind as { type?: unknown }).type === 'string') {
    return (kind as { type: string }).type;
  }
  return '';
}

const CODEX_CHANGE_VERBS: ReadonlyMap<string, string> = new Map([
  ['add', 'Write'],
  ['update', 'Edit'],
  ['delete', 'Delete'],
]);
const DEFAULT_CODEX_CHANGE_VERB = 'Change';

function codexFileChanges(args: unknown): { verb: string; path: string }[] {
  const raw = (args as { changes?: unknown } | null | undefined)?.changes;
  if (!Array.isArray(raw)) return [];
  return raw.map((entry) => {
    const e = (entry ?? {}) as { kind?: unknown; path?: unknown };
    return {
      verb: CODEX_CHANGE_VERBS.get(changeKindName(e.kind)) ?? DEFAULT_CODEX_CHANGE_VERB,
      path: typeof e.path === 'string' ? e.path : '',
    };
  });
}

function codexFileChangeLabel(args: unknown): string {
  return formatFileChangesLabel(codexFileChanges(args), 'Apply file changes');
}

function mcpToolSuffix(name: string): string | undefined {
  return parseMcpToolName(name)?.tool;
}

export function fullCommandForEngineTool(name: string, args: unknown): string | undefined {
  const a = args as Record<string, unknown> | null | undefined;
  if (!a) return undefined;
  const s = (k: string) => (typeof a[k] === 'string' ? (a[k] as string) : undefined);

  switch (name) {
    case 'run_bash': return s('command');
    case 'run_python': return s('code');
    case 'read_file':
    case 'write_file':
    case 'edit_file':
    case 'delete_file': return s('path');
    case 'copy_file': return s('destination');
    case 'import_file': return s('source_path');
    case 'browser_open':
    case 'http_request': return s('url');
    case 'web_search': return s('query');
    case 'execute_intent': return s('intent_id');
    case 'emit_event':
    case 'query_events': return s('event_type');
    case 'send_notification': return s('title');
    case 'send_email': return s('subject');
    case 'generate_image':
    case 'run_thread': return s('prompt');
    default:
      return parseMcpToolName(name) && Object.keys(a).length > 0 ? JSON.stringify(a, null, 2) : undefined;
  }
}

function formatTodoWriteList(todos: unknown): string | undefined {
  if (!Array.isArray(todos) || todos.length === 0) return undefined;
  const MARKERS: Record<string, string> = { completed: '[x]', in_progress: '[~]', pending: '[ ]' };
  return todos.map((t) => {
    const { content, activeForm, status } = (t ?? {}) as { content?: string; activeForm?: string; status?: string };
    const marker = MARKERS[status ?? ''] ?? '[?]';
    const text = (status === 'in_progress' && activeForm) ? activeForm : (content ?? '');
    return `${marker} ${text}`;
  }).join('\n');
}

function formatTodoItemsList(items: unknown): string | undefined {
  if (!Array.isArray(items) || items.length === 0) return undefined;
  return items.map((t) => {
    const { text, completed } = (t ?? {}) as { text?: string; completed?: boolean };
    return `${completed ? '[x]' : '[ ]'} ${text ?? ''}`;
  }).join('\n');
}

export function fullCommandForCCTool(name: string, args: unknown): string | undefined {
  const a = args as Record<string, unknown> | null | undefined;
  if (!a) return undefined;
  const s = (k: string) => (typeof a[k] === 'string' ? (a[k] as string) : undefined);

  switch (name) {
    case 'Read':
    case 'view':
    case 'read':
    case 'Edit':
    case 'MultiEdit':
    case 'edit':
    case 'Write':
    case 'create':
    case 'write':
    case 'NotebookEdit':
    case 'str_replace_editor': return filePathArg(a);
    case 'list_dir': return firstNonEmptyString(a, DIR_PATH_KEYS);
    case 'apply_patch': {
      const changes = patchFileChanges(args);
      if (changes.length > 0) return changes.map(c => `${c.verb} ${c.path}`).join('\n');
      return filePathArg(a);
    }
    case 'Bash':
    case 'bash':
    case 'shell':
    case 'run_shell_command':
    case 'powershell': return commandArg(a);
    case 'WebFetch':
    case 'web_fetch': return s('url');
    case 'Glob':
    case 'glob': return s('pattern');
    case 'Grep':
    case 'grep':
    case 'rg': return s('pattern') ?? s('query');
    case 'WebSearch':
    case 'web_search': return s('query');
    case 'Agent':
    case 'task': return s('prompt');
    case 'Skill':
    case 'skill': return s('skill') ?? s('name');
    case 'TodoWrite': return formatTodoWriteList(a.todos);
    case 'todo_list': return formatTodoItemsList(a.items);
    case 'update_todo': return formatTodoWriteList(a.todos) ?? formatTodoItemsList(a.items) ?? s('content');
    case 'report_intent': return s('intent');
    case 'sql': return s('query');
    case 'ask_user': return s('question');
    case 'command_execution': {
      const cmd = s('command');
      return cmd ? shellScriptBody(cmd) : undefined;
    }
    case 'file_change': {
      const changes = codexFileChanges(a);
      if (changes.length === 0 || changes.some(c => !c.path)) return undefined;
      return changes.map(c => `${c.verb} ${c.path}`).join('\n');
    }
    default: return undefined;
  }
}

/** @deprecated Fallback for old events without a stored description. New descriptions come from Rust `describe_tool()`. */
export function describeEngineTool(name: string, args: unknown): string {
  const a = args as Record<string, unknown> | null | undefined;
  const str = (key: string) => (a && typeof a[key] === 'string' ? a[key] as string : '');

  switch (name) {
    case 'read_file': return str('path') ? `Read ${basename(str('path'))}` : 'Read file';
    case 'write_file': return str('path') ? `Write ${basename(str('path'))}` : 'Write file';
    case 'edit_file': return str('path') ? `Edit ${basename(str('path'))}` : 'Edit file';
    case 'list_files': return 'List files';
    case 'copy_file': return str('destination') ? `Copy to ${basename(str('destination'))}` : 'Copy file';
    case 'delete_file': return str('path') ? `Delete ${basename(str('path'))}` : 'Delete file';
    case 'import_file': return str('source_path') ? `Import ${basename(str('source_path'))}` : 'Import file';
    case 'run_bash': return str('command') ? describeRun(str('command')) : 'Run bash';
    case 'run_python': return str('code') ? describeRun(str('code')) : (str('description') || 'Run Python');
    case 'execute_intent': return str('intent_id') ? `Run intent: ${str('intent_id')}` : 'Run intent';
    case 'emit_event': return str('event_type') ? `Emit ${str('event_type')}` : 'Emit event';
    case 'query_events': return str('event_type') ? `Query ${str('event_type')}` : 'Query events';
    case 'web_search': return str('query') ? `Search "${str('query')}"` : 'Web search';
    case 'http_request': return str('url') ? `HTTP ${str('method') || 'GET'} ${str('url').split('/').slice(0, 3).join('/')}` : 'HTTP request';
    case 'send_notification': return str('title') ? `Notify: ${str('title')}` : 'Send notification';
    case 'send_email': return str('subject') ? `Email: ${str('subject')}` : 'Send email';
    case 'read_emails': return 'Read emails';
    case 'read_email': return 'Read email';
    case 'fetch_news': return str('topic') ? `News: ${str('topic')}` : 'Fetch news';
    case 'browser_open': return str('url') ? `Open ${str('url').split('/').slice(0, 3).join('/')}` : 'Open browser';
    case 'browser_extract': return 'Extract page content';
    case 'browser_click': return str('selector') ? `Click ${str('selector')}` : 'Click element';
    case 'browser_type': return 'Type text';
    case 'browser_eval': return 'Run browser script';
    case 'browser_screenshot': return 'Take screenshot';
    case 'browser_close': return 'Close browser';
    case 'git_clone': return str('url') ? `Clone ${basename(str('url'))}` : 'Clone repo';
    case 'create_app': return str('name') ? `Create app: ${str('name')}` : 'Create app';
    case 'create_trigger': return str('name') ? `Schedule: ${str('name')}` : 'Create trigger';
    case 'run_claude': return 'Run Claude Code';
    case 'request_read': return a?.read === false ? 'No read needed' : 'Asking you to read this reply';
    case 'correct_memory': return 'Correct memory';
    case 'set_language': return str('language') ? `Set language: ${str('language')}` : 'Set language';
    case 'set_timezone': return str('timezone') ? `Set timezone: ${str('timezone')}` : 'Set timezone';
    case 'refresh_app': { const n = str('app_name') || str('app_id'); return n ? `Refresh ${n}` : 'Refresh app'; }
    case 'capture_app': { const n = str('app_name') || str('app_id'); return n ? `Capture ${n}` : 'Capture app'; }
    case 'request_credential': return str('service_name') ? `Request ${str('service_name')} credential` : 'Request credential';
    case 'configure_email': return 'Configure email';
    case 'connect_oauth_account': return str('provider') ? `Connect ${str('provider')}` : 'Connect account';
    case 'navigate_ui': {
      const target = str('target');
      if (target === 'app' || target === 'app-ui') { const n = str('app_name') || str('app_id'); return n ? `Open ${n}` : 'Open app'; }
      if (target === 'file') return str('file_path') ? `Open ${basename(str('file_path'))}` : 'Open file';
      if (target === 'url') return str('url') ? `Open ${str('url').split('/').slice(0, 3).join('/')}` : 'Open URL';
      return target ? `Open ${target}` : 'Navigate UI';
    }
    case 'notifications':
    case 'read_notifications': {
      const a = str('action');
      if (a === 'mark_read') return 'Mark notification read';
      if (a === 'mark_all_read') return 'Mark all notifications read';
      return 'Read notifications';
    }
    case 'triggers': {
      const a = str('action');
      if (a === 'create') return str('name') ? `Schedule: ${str('name')}` : 'Create trigger';
      if (a === 'update') return str('name') ? `Update trigger: ${str('name')}` : 'Update trigger';
      if (a === 'delete') return 'Delete trigger';
      if (a === 'pause') return 'Pause trigger';
      if (a === 'resume') return 'Resume trigger';
      return 'List triggers';
    }
    case 'trigger_groups': {
      const a = str('action');
      if (a === 'create') return str('name') ? `Create group: ${str('name')}` : 'Create trigger group';
      if (a === 'rename') return str('name') ? `Rename group: ${str('name')}` : 'Rename trigger group';
      if (a === 'reorder') return 'Reorder trigger groups';
      if (a === 'delete') return 'Delete trigger group';
      return 'List trigger groups';
    }
    case 'preferences': {
      const a = str('action');
      if (a === 'set') return str('key') ? `Set ${str('key')}` : 'Set preference';
      return 'Read preferences';
    }
    case 'mcp': {
      const a = str('action');
      if (a === 'setup') return str('name') ? `Setup MCP: ${str('name')}` : 'Setup MCP server';
      if (a === 'enable') return str('id') ? `Enable MCP: ${str('id')}` : 'Enable MCP server';
      if (a === 'disable') return str('id') ? `Disable MCP: ${str('id')}` : 'Disable MCP server';
      if (a === 'start') return 'Start MCP server';
      if (a === 'stop') return 'Stop MCP server';
      if (a === 'remove') return 'Remove MCP server';
      return 'List MCP servers';
    }
    case 'plugins': {
      const a = str('action');
      if (a === 'install') return str('source') ? `Install plugin: ${basename(str('source'))}` : 'Install plugin';
      if (a === 'register_marketplace') return 'Register marketplace';
      if (a === 'update') return str('id') ? `Update plugin: ${str('id')}` : 'Update plugin';
      if (a === 'uninstall') return str('id') ? `Uninstall plugin: ${str('id')}` : 'Uninstall plugin';
      return 'Check plugin updates';
    }
    case 'events': {
      const a = str('action');
      if (a === 'emit') return str('event_type') ? `Emit ${str('event_type')}` : 'Emit event';
      if (a === 'count') return 'Count events';
      return str('event_type') ? `Query ${str('event_type')}` : 'Query events';
    }
    case 'changes': {
      const a = str('action');
      if (a === 'apply') return 'Apply change';
      return 'List changes';
    }
    case 'thread_queue': {
      const a = str('action');
      if (a === 'update_policy') return 'Update Thread Queue policy';
      if (a === 'run_now') return 'Run queued entry now';
      if (a === 'drop') return 'Drop queued entry';
      return 'List Thread Queue';
    }
    case 'memory': {
      const a = str('action');
      if (a === 'search') return 'Search memory';
      if (a === 'source') return 'Trace memory to its conversation';
      return 'Correct memory';
    }
    case 'threads': {
      const a = str('action');
      if (a === 'count') return 'Count threads';
      if (a === 'search') return 'Search past conversations';
      return 'List threads';
    }
    case 'enable_push_notifications': return 'Enable push notifications';
    case 'setup_mcp_server': return str('name') ? `Setup MCP: ${str('name')}` : 'Setup MCP server';
    case 'list_mcp_servers': return 'List MCP servers';
    case 'start_mcp_server': return str('id') ? `Start MCP: ${str('id')}` : 'Start MCP server';
    case 'stop_mcp_server': return str('id') ? `Stop MCP: ${str('id')}` : 'Stop MCP server';
    case 'enable_mcp_server': return str('id') ? `Enable MCP: ${str('id')}` : 'Enable MCP server';
    case 'disable_mcp_server': return str('id') ? `Disable MCP: ${str('id')}` : 'Disable MCP server';
    case 'remove_mcp_server': return str('id') ? `Remove MCP: ${str('id')}` : 'Remove MCP server';
    case 'list_apps': return 'List apps';
    case 'list_triggers': return 'List triggers';
    case 'update_trigger': return str('name') ? `Update trigger: ${str('name')}` : 'Update trigger';
    case 'delete_trigger': return 'Delete trigger';
    case 'browser_forget_login': return 'Forget browser login';
    case 'browser_clear_data': return 'Clear browser data';
    case 'run_thread': return str('prompt') ? `Run thread: ${str('prompt').slice(0, 50)}` : 'Run thread';
    case 'generate_image': return str('prompt') ? `Generate image: ${str('prompt').slice(0, 44)}` : 'Generate image';
    case 'manage_repositories': return 'Manage repositories';
    default: { const s = name.replace(/_/g, ' '); return s.charAt(0).toUpperCase() + s.slice(1); }
  }
}

/** @deprecated Fallback for old events without a stored description. New descriptions come from Rust `describe_cc_tool()`. */
export function describeCCTool(name: string, args: unknown): string {
  const a = args as Record<string, unknown> | null | undefined;
  const str = (key: string) => (a && typeof a[key] === 'string' ? a[key] as string : '');

  switch (name) {
    case 'Read':
    case 'view':
    case 'read': {
      const p = a ? filePathArg(a) : undefined;
      return p ? `Read ${basename(p)}` : 'Read file';
    }
    case 'Edit':
    case 'MultiEdit':
    case 'edit': {
      const p = a ? filePathArg(a) : undefined;
      return p ? `Edit ${basename(p)}` : 'Edit file';
    }
    case 'str_replace_editor': {
      const p = a ? filePathArg(a) : undefined;
      const cmd = str('command');
      const verb = cmd === 'view' ? 'Read' : cmd === 'create' ? 'Write' : 'Edit';
      return p ? `${verb} ${basename(p)}` : `${verb} file`;
    }
    case 'Write':
    case 'create':
    case 'write': {
      const p = a ? filePathArg(a) : undefined;
      return p ? `Write ${basename(p)}` : 'Write file';
    }
    case 'apply_patch': {
      const changes = patchFileChanges(args);
      if (changes.length > 0) return formatFileChangesLabel(changes, 'Apply file changes');
      const p = a ? filePathArg(a) : undefined;
      return p ? `Edit ${basename(p)}` : 'Apply file changes';
    }
    case 'list_dir': {
      const p = a ? firstNonEmptyString(a, DIR_PATH_KEYS) : undefined;
      return p ? `List ${dirBasename(p)}` : 'List directory';
    }
    case 'Glob':
    case 'glob': return str('pattern') ? `Find ${str('pattern')}` : 'Find files';
    case 'Grep':
    case 'grep':
    case 'rg': {
      const pat = str('pattern') || str('query');
      return pat ? `Search '${pat}'` : 'Search code';
    }
    case 'Bash':
    case 'bash':
    case 'shell':
    case 'run_shell_command':
    case 'powershell': {
      const cmd = a ? commandArg(a) : undefined;
      return cmd ? describeRun(cmd) : 'Run command';
    }
    case 'WebFetch':
    case 'web_fetch': return str('url') ? `Fetch ${str('url').split('/').slice(0, 3).join('/')}` : 'Fetch URL';
    case 'WebSearch':
    case 'web_search': return str('query') ? `Search '${str('query')}'` : 'Web search';
    case 'Agent':
    case 'task': return str('description') || 'Run agent';
    case 'Skill':
    case 'skill': {
      const sk = str('skill') || str('name');
      return sk ? `Run skill: ${sk}` : 'Run skill';
    }
    case 'NotebookEdit': {
      const p = a ? filePathArg(a) : undefined;
      return p ? `Edit ${basename(p)}` : 'Edit notebook';
    }
    case 'TodoWrite':
    case 'todo_list':
    case 'update_todo': return 'Update plan';
    case 'ExitPlanMode': return 'Present plan for approval';
    case 'ask_user_question':
    case 'AskUserQuestion':
    case 'ask_user': {
      const direct = str('question').trim().split('\n')[0]?.trim() ?? '';
      if (direct) return `Ask: ${direct.slice(0, 60)}`;
      const questions = Array.isArray(a?.questions) ? a.questions : null;
      if (questions && questions.length > 1) return `Ask ${questions.length} questions`;
      if (questions && questions.length === 1 && questions[0] && typeof questions[0] === 'object') {
        const first = questions[0] as Record<string, unknown>;
        const raw = (typeof first.question === 'string' && first.question.trim())
          || (typeof first.header === 'string' && first.header.trim())
          || '';
        const q = raw.split('\n')[0]?.trim() ?? '';
        if (q) return `Ask: ${q.slice(0, 60)}`;
      }
      return 'Ask user';
    }
    case 'submit_review_verdict': return 'Submit review verdict';
    case 'report_intent': {
      const intent = str('intent').trim().split('\n')[0]?.trim() ?? '';
      return intent ? intent.slice(0, 60) : 'Report intent';
    }
    case 'sql': {
      const desc = str('description').trim();
      if (desc) return desc;
      const q = str('query').trim().split('\n')[0]?.trim() ?? '';
      return q ? `SQL: ${q.slice(0, 60)}` : 'Run SQL';
    }
    case 'command_execution': return describeRun(shellScriptBody(str('command')));
    case 'file_change': return codexFileChangeLabel(a);
    default:
      if (name.startsWith('mcp__')) return `MCP: ${mcpToolSuffix(name) ?? name}`;
      if (name.includes('_') || name.includes('-')) {
        const words = name.split(/[_-]+/).filter(Boolean);
        if (words.length > 0) {
          const joined = words.join(' ');
          return joined[0].toUpperCase() + joined.slice(1);
        }
      }
      return name;
  }
}
