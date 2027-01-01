import { restoreAdmissionEpoch } from './restoreAdmission';

type ReadState = { epoch: number } | 'waiting' | null;

export function trackAdmittedRead() {
  let active: ReadState = null;
  let completedEpoch = 0;
  let retryOnFailureForEpoch = 0;

  return {
    markWaiting(): void { active = 'waiting'; },

    start(): void { active = { epoch: restoreAdmissionEpoch() }; },

    finish(success: boolean): boolean {
      const epoch = active && active !== 'waiting' ? active.epoch : 0;
      active = null;
      if (epoch === 0) return false;
      if (success) completedEpoch = epoch;
      if (retryOnFailureForEpoch !== epoch) return false;
      retryOnFailureForEpoch = 0;
      return !success;
    },

    needsRefresh(epoch = 0, idle = false): boolean {
      if (epoch === 0) return !idle;
      if (epoch < restoreAdmissionEpoch() || epoch <= completedEpoch) return false;
      if (idle || active === 'waiting' || active?.epoch === epoch) {
        retryOnFailureForEpoch = epoch;
        return false;
      }
      return true;
    },
  };
}
