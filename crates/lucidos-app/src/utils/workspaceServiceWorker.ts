import { HOME_REMOTE_GATEWAY, HOME_WORKSPACE_ID, withHomeBase } from './basePath';

export function workspaceServiceWorkerUrl(): string {
  return HOME_REMOTE_GATEWAY === null
    ? withHomeBase('/sw.js')
    : `/~/sw.js?workspace=${encodeURIComponent(HOME_WORKSPACE_ID!)}`;
}
