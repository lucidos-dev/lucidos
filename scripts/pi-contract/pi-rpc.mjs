import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';

export const LOCKDOWN_ARGS = [
  '--mode', 'rpc',
  '--no-approve',
  '--no-extensions',
  '--no-mcp',
  '--no-skills',
  '--no-prompt-templates',
  '--no-themes',
  '--offline',
];

export function spawnPi({ bin, cwd, agentDir, sessionDir, home, extension, model, args = [], env = {} }) {
  const argv = [...LOCKDOWN_ARGS, '--agent-dir', agentDir, '--session-dir', sessionDir];
  if (extension) argv.push('--extension', extension);
  if (model) argv.push('--model', model);
  argv.push(...args);

  const child = spawn(bin, argv, {
    cwd,
    env: { PATH: process.env.PATH, HOME: home, PI_OFFLINE: '1', ...env },
    stdio: ['pipe', 'pipe', 'pipe'],
  });

  const records = [];
  const waiters = [];
  let stderr = '';
  let exit = null;
  let nextId = 1;

  createInterface({ input: child.stdout }).on('line', (line) => {
    let record;
    try {
      record = JSON.parse(line);
    } catch {
      record = { type: 'unparsed', line };
    }
    records.push(record);
    for (const waiter of [...waiters]) waiter.check();
  });
  child.stderr.on('data', (d) => {
    stderr += d.toString('utf8');
  });
  const exited = new Promise((resolve) => {
    child.on('exit', (code, signal) => {
      exit = { code, signal };
      for (const waiter of [...waiters]) waiter.check();
      resolve(exit);
    });
  });

  function waitFor(predicate, { timeoutMs = 15000, from = 0, label = 'record' } = {}) {
    return new Promise((resolve, reject) => {
      let cursor = from;
      const waiter = {
        check() {
          for (; cursor < records.length; cursor += 1) {
            if (predicate(records[cursor])) {
              done();
              resolve({ record: records[cursor], index: cursor });
              return;
            }
          }
          if (exit) {
            done();
            reject(new Error(`pi exited (${JSON.stringify(exit)}) before ${label}\nstderr: ${stderr}`));
          }
        },
      };
      const timer = setTimeout(() => {
        done();
        reject(new Error(`timed out waiting for ${label}\nlast records: ${JSON.stringify(records.slice(-6))}\nstderr: ${stderr}`));
      }, timeoutMs);
      function done() {
        clearTimeout(timer);
        const at = waiters.indexOf(waiter);
        if (at >= 0) waiters.splice(at, 1);
      }
      waiters.push(waiter);
      waiter.check();
    });
  }

  function write(command) {
    child.stdin.write(`${JSON.stringify(command)}\n`);
  }

  async function send(command, options) {
    const id = `c${nextId}`;
    nextId += 1;
    write({ id, ...command });
    const { record } = await waitFor((r) => r.type === 'response' && r.id === id, {
      label: `response to ${command.type}`,
      ...options,
    });
    return record;
  }

  return {
    child,
    records,
    exited,
    argv,
    write,
    send,
    waitFor,
    mark: () => records.length,
    stderr: () => stderr,
    exit: () => exit,
    async close() {
      if (!exit) {
        child.stdin.end();
        const timer = setTimeout(() => child.kill('SIGKILL'), 3000);
        await exited;
        clearTimeout(timer);
      }
    },
  };
}
