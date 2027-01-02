import { peerClient } from '../../../../packages/lucidos-sdk/src/_peerScope';
import { pageSetup } from '../store/workspaceState';
import { HOME_WORKSPACE_ID } from './basePath';
import { installWorkspaceStorage } from './workspaceStorage';

pageSetup(() => {
  if (typeof localStorage !== 'undefined') installWorkspaceStorage(localStorage, HOME_WORKSPACE_ID, peerClient());
});
