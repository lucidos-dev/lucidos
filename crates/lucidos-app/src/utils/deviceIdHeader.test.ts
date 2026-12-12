// @vitest-environment jsdom
import { afterEach, expect, it } from 'vitest';
import { HEADER_DEVICE_ID } from '@lucidos/engine-constants';
import { DEVICE_ID_KEY, deviceIdHeader, setRelayedDeviceId } from './deviceIdHeader';

afterEach(() => {
  setRelayedDeviceId(null);
  localStorage.clear();
});

it('uses the relayed identity for this page without replacing its direct-route identity', () => {
  localStorage.setItem(DEVICE_ID_KEY, 'direct-device');
  setRelayedDeviceId('relayed-device');
  expect(deviceIdHeader()).toEqual({ [HEADER_DEVICE_ID]: 'relayed-device' });
  expect(localStorage.getItem(DEVICE_ID_KEY)).toBe('direct-device');
  setRelayedDeviceId(null);
  expect(deviceIdHeader()).toEqual({ [HEADER_DEVICE_ID]: 'direct-device' });
});
