export function browserLocks() {
  const held = new Map<string, Promise<unknown>>();
  const manager = () => ({
    request<T>(name: string, options: LockOptions, body: (lock: Lock | null) => T | Promise<T>): Promise<T> {
      const previous = held.get(name);
      if (options.ifAvailable && previous) return Promise.resolve(body(null));
      const request = (previous ?? Promise.resolve()).then(() => {
        options.signal?.throwIfAborted();
        return body({ name, mode: 'exclusive' });
      });
      const done = request.catch(() => {});
      held.set(name, done);
      void done.then(() => { if (held.get(name) === done) held.delete(name); });
      return request;
    },
    async query(): Promise<LockManagerSnapshot> {
      return { held: [...held.keys()].map((name) => ({ name, mode: 'exclusive' })), pending: [] };
    },
  });
  return { manager, names: () => [...held.keys()] };
}
