(() => {
  const link = document.querySelector('[data-diagnostic-source]');
  const dialog = document.querySelector('[data-diagnostic-dialog]');
  const form = dialog.querySelector('[data-diagnostic-form]');
  const select = form.elements.destination;
  const note = form.elements.note;
  const consent = form.querySelector('[data-diagnostic-consent]');
  const status = form.querySelector('[data-diagnostic-status]');
  const save = form.querySelector('[data-diagnostic-save]');
  const send = form.querySelector('[data-diagnostic-send]');
  const close = form.querySelector('[data-diagnostic-close]');
  const copy = form.querySelector('[data-diagnostic-copy]');
  const root = '/~/api/v1/diagnostic-bundles';
  const source = link.dataset.diagnosticSource;
  let options, working, finished, uncertain, code;

  function current() { return options?.destinations[select.selectedIndex]; }
  function overLimit() { return options && Array.from(note.value).length > options.note_max_chars; }
  function update() {
    const choice = current();
    const tooLong = overLimit();
    const noteText = note.value ? ` ${options?.note_consent ?? ''}` : '';
    consent.textContent = choice && !finished ? choice.consent + noteText : '';
    if (tooLong) status.textContent = `Use at most ${options.note_max_chars} characters.`;
    if (choice?.unavailable) status.textContent = choice.unavailable;
    const blocked = !choice || Boolean(choice.unavailable) || tooLong || working || finished;
    send.disabled = blocked || uncertain;
    save.disabled = blocked;
    close.disabled = working;
    select.disabled = !options || working || finished;
    note.disabled = working || finished;
  }

  async function checked(path, init) {
    const response = await fetch(`${root}/${path}`, init);
    if (response.ok) return response;
    const error = await response.json().catch(() => null);
    throw Object.assign(new Error(error?.error ?? `The gateway refused the request (${response.status}).`), {
      httpCode: response.status,
      unchanged: error?.changed === false,
    });
  }

  link.addEventListener('click', async (event) => {
    event.preventDefault();
    if (dialog.open) return;
    options = null;
    working = false;
    finished = false;
    uncertain = false;
    code = null;
    copy.hidden = true;
    close.textContent = 'Cancel';
    select.replaceChildren();
    note.value = '';
    status.textContent = 'Finding recipients…';
    update();
    dialog.showModal();
    const load = new AbortController();
    dialog.addEventListener('close', () => load.abort(), { once: true });
    try {
      const query = new URLSearchParams({ source });
      const response = await checked(`options?${query}`, { signal: load.signal });
      const data = await response.json();
      if (load.signal.aborted) return;
      options = data;
      options.destinations.forEach((entry) => {
        const option = document.createElement('option');
        option.textContent = entry.label;
        option.disabled = Boolean(entry.unavailable);
        select.append(option);
      });
      select.selectedIndex = 0;
      status.textContent = options.unreachable_gateways.length
        ? `Unavailable gateways: ${options.unreachable_gateways.join(', ')}` : '';
      update();
    } catch (error) {
      if (!load.signal.aborted) status.textContent = error.message;
    }
  });

  select.addEventListener('change', () => { status.textContent = ''; update(); });
  note.addEventListener('input', () => { status.textContent = ''; update(); });
  close.addEventListener('click', () => dialog.close());
  dialog.addEventListener('cancel', (event) => { if (working) event.preventDefault(); });
  copy.addEventListener('click', async () => {
    try { await navigator.clipboard.writeText(code); copy.textContent = 'Copied'; }
    catch { status.textContent = `Copy this report code: ${code}`; }
  });

  async function submit(path) {
    const choice = current();
    if (!choice || choice.unavailable || overLimit() || working || finished || (uncertain && path === 'send')) return;
    working = true;
    status.textContent = path === 'send' ? 'Sending…' : 'Preparing file…';
    update();
    try {
      const response = await checked(path, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ source, destination: choice.destination, note: note.value || null }),
      });
      if (path === 'send') {
        const result = await response.json();
        code = result.report_code;
        const headline = code ? `Sent. Report code ${code}.` : `Sent to ${result.destination}.`;
        const recording = result.recording === 'pending' ? ' The workspace will record the send when it can.'
          : result.recording === 'unavailable' ? ' The workspace could not record the send.' : '';
        status.textContent = headline + recording;
        copy.hidden = !code;
        copy.textContent = 'Copy code';
      } else {
        const url = URL.createObjectURL(await response.blob());
        const a = document.createElement('a');
        a.href = url;
        a.download = choice.destination.kind === 'maintainer' ? 'diagnostics.age' : 'diagnostics.json.zst';
        a.click();
        setTimeout(() => URL.revokeObjectURL(url), 0);
        status.textContent = 'Diagnostic file downloaded. Nothing was sent.';
      }
      finished = true;
      close.textContent = 'Done';
    } catch (error) {
      const definite = error.httpCode !== undefined && (error.httpCode < 500 || error.unchanged);
      uncertain = uncertain || (path === 'send' && !definite);
      status.textContent = uncertain && path === 'send'
        ? 'Lucidos did not receive an answer. Check the recipient before sending again.' : error.message;
    } finally {
      working = false;
      update();
    }
  }

  form.addEventListener('submit', (event) => { event.preventDefault(); void submit('send'); });
  save.addEventListener('click', () => { void submit('download'); });
})();
