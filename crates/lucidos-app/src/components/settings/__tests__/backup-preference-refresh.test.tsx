// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { BackupSection } from '../BackupSection';
import { backupPreferencesVersion, backupStatusVersion, knownOAuthProviders, showToast } from '../../../store/store';
import { grantOAuthScope } from '../../../store/actions/oauth';
import * as api from '../../../api/client';

vi.mock('../../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/client')>()),
  getBackupProviders: vi.fn(),
  getBackupSchedule: vi.fn(),
  getBackupRetention: vi.fn(),
  getBackupKeys: vi.fn(),
  getBackupStatus: vi.fn(),
  getHistoryCopy: vi.fn(),
  setBackupSchedule: vi.fn(),
  setBackupRetention: vi.fn(),
}));
vi.mock('../../../store/actions/oauth', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../store/actions/oauth')>()),
  grantOAuthScope: vi.fn(),
}));
vi.mock('../../../store/store', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../store/store')>()),
  showToast: vi.fn(),
}));
vi.mock('../../shared/Dropdown', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../shared/Dropdown')>()),
  Dropdown: ({ options, value, disabled, onChange }: {
    options: { value: string; label: string }[];
    value: string;
    disabled?: boolean;
    onChange: (value: string) => void;
  }) => (
    <select value={value} disabled={disabled} onChange={(event) => onChange(event.currentTarget.value)}>
      {options.map(option => <option key={option.value} value={option.value}>{option.label}</option>)}
    </select>
  ),
}));

const drive: api.BackupProviderInfo = { id: 'google_drive', name: 'Drive', connected: true, ready: false, missing_scopes: [], folder_url: null };
const dropbox = { ...drive, id: 'dropbox', name: 'Dropbox', connected: false };
const providers = [drive, dropbox];
const daily = '0 0 3 * * *';
const schedule = { schedule: daily, provider: drive.id };
const idleStatus: api.BackupStatus = {
  running: false, last_run: null, latest_backup: null, age_seconds: null, stale: false, list_error: null,
};
let host: HTMLDivElement;

beforeEach(() => {
  vi.resetAllMocks();
  vi.useFakeTimers();
  vi.mocked(api.getBackupProviders).mockResolvedValue(providers);
  vi.mocked(api.getBackupSchedule).mockResolvedValue(schedule);
  vi.mocked(api.getBackupRetention).mockResolvedValue({ keep: 3 });
  vi.mocked(api.getBackupKeys).mockResolvedValue({ recipient: null, pending: false, legacy_key: false, secs_since_verified: null });
  vi.mocked(api.getBackupStatus).mockResolvedValue(idleStatus);
  vi.mocked(api.getHistoryCopy).mockResolvedValue({ state: 'building' });
  knownOAuthProviders.value = { status: 'failed', error: 'Offline' };
  host = document.createElement('div');
  document.body.append(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  vi.useRealTimers();
});

async function flush() {
  await act(async () => { await vi.advanceTimersByTimeAsync(0); });
}

async function mount() {
  act(() => render(<BackupSection />, host));
  await flush();
}

function control(name: 'provider' | 'schedule' | 'retention') {
  return host.querySelector<HTMLSelectElement>(`[data-search-anchor="backup:${name}"] select`);
}

function pick(name: Parameters<typeof control>[0], value: string) {
  const select = control(name);
  if (!select || select.disabled) throw new Error(`Disabled or missing backup ${name} control`);
  act(() => {
    select.value = value;
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
}

function refresh() {
  act(() => { backupPreferencesVersion.value++; });
}

it('seeds the provider and schedule together without writing retention', async () => {
  let land!: (value: api.BackupSchedule) => void;
  vi.mocked(api.getBackupSchedule).mockReturnValueOnce(new Promise(resolve => { land = resolve; }));
  vi.mocked(api.getBackupRetention).mockRejectedValueOnce(new Error('retention read'));
  await mount();
  expect(control('provider')).toBeNull();
  expect(control('retention')).toBeNull();
  land({ ...schedule, provider: dropbox.id });
  await flush();
  expect(control('provider')?.value).toBe(dropbox.id);
  expect(control('schedule')?.value).toBe(daily);
  expect(control('retention')).not.toBeNull();
  expect(api.setBackupRetention).not.toHaveBeenCalled();
  pick('retention', '20');
  expect(api.setBackupRetention).toHaveBeenCalledExactlyOnceWith(20);
});

it('does not present a schedule or offer a provider write when the schedule read failed', async () => {
  vi.mocked(api.getBackupSchedule).mockRejectedValueOnce(new Error('schedule read'));
  await mount();
  expect(control('schedule')).toBeNull();
  expect(control('provider')?.disabled).toBe(true);
  expect(api.setBackupSchedule).not.toHaveBeenCalled();
});

it('keeps loaded controls and their last known values during a silent refresh', async () => {
  let fail!: (reason: Error) => void;
  vi.mocked(api.getBackupSchedule).mockReturnValueOnce(Promise.resolve(schedule))
    .mockReturnValueOnce(new Promise((_, reject) => { fail = reject; }));
  await mount();
  refresh();
  await act(async () => { await vi.advanceTimersByTimeAsync(1_000); });
  expect(api.getBackupSchedule).toHaveBeenCalledTimes(2);
  expect(control('schedule')?.value).toBe(daily);
  expect(control('retention')?.value).toBe('3');
  fail(new Error('background read'));
  await flush();
  expect(control('schedule')?.value).toBe(daily);
  expect(control('provider')?.value).toBe(drive.id);
  expect(showToast).not.toHaveBeenCalled();
});

it('holds both controls during a provider write and discards a refresh that started before it', async () => {
  let landStale!: (value: api.BackupSchedule) => void;
  let landWrite!: () => void;
  await mount();
  vi.mocked(api.getBackupSchedule).mockReturnValueOnce(new Promise(resolve => { landStale = resolve; }));
  vi.mocked(api.setBackupSchedule).mockReturnValueOnce(new Promise(resolve => { landWrite = resolve; }));
  refresh();
  pick('provider', dropbox.id);
  expect(api.setBackupSchedule).toHaveBeenCalledExactlyOnceWith(dropbox.id, daily);
  expect(control('provider')?.disabled).toBe(true);
  expect(control('schedule')?.disabled).toBe(true);
  expect(control('provider')?.value).toBe(dropbox.id);
  landStale(schedule);
  await flush();
  expect(control('provider')?.value).toBe(dropbox.id);

  vi.mocked(api.getBackupSchedule).mockResolvedValue({ ...schedule, provider: dropbox.id });
  refresh();
  expect(api.getBackupSchedule).toHaveBeenCalledTimes(2);
  await act(async () => landWrite());
  await flush();
  expect(api.getBackupSchedule).toHaveBeenCalledTimes(3);
  expect(control('provider')?.value).toBe(dropbox.id);
  expect(control('schedule')?.disabled).toBe(false);
});

it('does not apply an earlier provider verdict during a grant', async () => {
  let landStale!: (value: api.BackupProviderInfo[]) => void;
  let finishGrant!: (value: boolean) => void;
  await mount();
  vi.mocked(api.getBackupProviders).mockReturnValueOnce(new Promise(resolve => { landStale = resolve; }));
  vi.mocked(grantOAuthScope).mockReturnValueOnce(new Promise(resolve => { finishGrant = resolve; }));
  refresh();
  const grant = [...host.querySelectorAll('button')].find(button => button.textContent === 'Grant access');
  if (!grant) throw new Error('No backup grant button');
  act(() => grant.click());
  expect(grantOAuthScope).toHaveBeenCalledTimes(1);
  landStale([{ ...drive, connected: false }, dropbox]);
  await flush();
  expect(host.textContent).toContain('Waiting for browser');
  expect(host.textContent).not.toContain('Connect Drive');
  vi.mocked(api.getBackupProviders).mockResolvedValue([{ ...drive, ready: true }, dropbox]);
  await act(async () => finishGrant(true));
  await flush();
  expect(host.textContent).not.toContain('Grant access');
});

it('keeps polling after a terminal refresh still reports pruning in progress', async () => {
  vi.mocked(api.getBackupProviders).mockResolvedValue([{ ...drive, ready: true }, dropbox]);
  await mount();
  expect(api.getBackupStatus).toHaveBeenCalledTimes(1);
  vi.mocked(api.getBackupStatus).mockResolvedValueOnce({ ...idleStatus, running: true });
  act(() => { backupStatusVersion.value++; });
  await flush();
  expect(api.getBackupStatus).toHaveBeenCalledTimes(2);
  expect(host.textContent).toContain('Backup in progress');
  await act(async () => { await vi.advanceTimersByTimeAsync(5_000); });
  expect(api.getBackupStatus).toHaveBeenCalledTimes(3);
  expect(host.textContent).not.toContain('Backup in progress');
});

it('separates the setup button label from the rest of the sentence', async () => {
  await mount();
  const button = [...host.querySelectorAll('button')].find(button => button.textContent?.trim() === 'Ask Lucidos to set this up');
  expect(button?.parentElement?.textContent?.replace(/\s+/g, ' ').trim())
    .toBe('Ask Lucidos to set this up if you would rather be walked through it.');
});
