---
name: Backups
description: Workspace backups and local snapshots: coverage, the encrypted archive, the schedule, the backup key, retention, staleness, provider scopes, and snapshot restore. Load for "when is my next backup", "back up to Dropbox", "snapshot before this", or a restore.
---

# Backups

A **backup** is one encrypted archive of a workspace, uploaded to a cloud
provider. Restoring it recreates the workspace's files and database on a fresh
machine.

For an in-place copy before risky work on this machine, use
[workspace snapshots](backups/workspace-snapshots.md)
(`system-knowhow/backups/workspace-snapshots`). A snapshot replaces the same
workspace through the gateway; an encrypted backup restores into a new workspace.
Snapshots need the existing key store and do not replace off-machine backups.

## What a backup contains

The pipeline is: `pg_dump` the workspace database → `tar` the workspace files →
`zstd` compress → seal with [age](https://age-encryption.org) to the workspace's
*backup recipient* → upload to the provider. The archive ends in `.age`.

Each cloud backup stages its bundles, database dump and archives in a unique
private temporary directory. This uses the private `tmp/` entry, normally
`~/.lucidos/private/tmp/`, including relocated private storage.
The existing private subtree blocks sandboxed agent access to plaintext scratch.

Allow space on private storage for the dump, bundles and both archives at once.
Its capacity can differ from workspace storage, independently of OS temporary settings.
The archive and size estimate exclude the resolved private subtree, including
scratch, even inside a workspace or its relocated `data/` tree. Backup refuses
a workspace or whole data tree inside private storage.

Normal completion or errors remove scratch;
abrupt process termination can leave it on disk inside the protected subtree.

Included:

- The workspace **database**: the event store and all projections, as a
  `pg_dump` custom-format archive at the archive root.
- The workspace **files** under the workspace dir, **including `.git/`** (artifact
  version history).
- The branches of **pending changes** in repositories outside the workspace,
  such as a Lucidos source checkout, as git bundles. Only commits `main` lacks
  are bundled. A backup that cannot read such a repository fails rather than
  leave the work out.

Excluded:

- **The workspace's `.lucidos/`**: runtime files, worktrees and protected
  workspace records. Restore provisions a workspace without copying these records.
- **`data/postgres/`** and any `data/postgres.*` siblings: `pg_dump` captures
  the live PGDATA instead.
- **User-level data outside this workspace**, such as gateway registries,
  Trash, caches and shared integration data under `~/.lucidos/`. A backup
  still includes this workspace's eligible files if it lives under
  `~/.lucidos/workspaces/`.
- Anything matched by the workspace's optional **`data/.backupignore`**
  (gitignore-style, workspace-relative paths).
- **Symlinks**: the backup does not follow them, so their targets are not
  archived. Following every link would upload files from anywhere on the
  machine. The exception is a top-level **`data`** symlink that relocates the
  whole tree to another disk: the backup follows it. `.backupignore` matches the
  link's path inside the workspace, so it cannot refuse a link's target.

## The schedule (in the user's timezone)

The schedule is a **6-field cron expression** (`second minute hour day-of-month
month day-of-week`) in the **user's timezone** (the `timezone` preference), like
triggers. So `0 0 3 * * *` ("daily at 03:00") fires at 03:00 **local** time, not
UTC. Changing the `timezone` preference re-aligns the backup with no restart.

The schedule, provider, and retention are ordinary agent-settable preferences:

| Key | Value | Meaning |
|---|---|---|
| `backup_schedule` | a 6-field cron, or `off` | When automatic backups run (user's timezone). `off` disables them. |
| `backup_provider` | `google_drive` \| `dropbox` | Where to upload. Independent of `backup_schedule`: a destination stays configured with the schedule `off`, and the Backup page opens on it. The account itself is connected in **Settings → Accounts**, not here. |
| `backup_retention` | `1`–`1000` | How many recent backups to keep; older backups from this copy are pruned after each success. The UI dropdown offers 1, 3, 5, 10, 20 and 50. |

Every new archive is named
`lucidos-backup-{name}-{YYYYMMDD-HHMMSS}-o{origin}.age` (`.enc` with a legacy
backup key). The *backup origin* identifies the workspace copy that wrote it.
Retention and the Backup page's latest cloud backup use that copy's archives.
Archives without an origin remain available for restore and are kept by
automatic retention.

Set them with `preferences(action="set")`, for example `preferences(action="set", key="backup_schedule",
value="0 0 3 * * *")` then `preferences(action="set", key="backup_provider",
value="google_drive")`. The schedule re-registers immediately, with no restart.
With no connected account, scheduled backups still run but the upload fails.

**Engine start runs one missed backup.** Lucidos checks the first slot after
the latest of three times: the start of the last completed backup, the last
change to `backup_schedule`, and the last snapshot restore. When that slot has already passed, it runs one
backup at once, however many slots it missed. Only a completed backup counts,
so a failed one runs again on the next start. Setting or changing the schedule
never triggers it: a schedule set at 10:00 does not back up for the 03:00 slot
that morning.

**A backup keeps the computer awake while it runs**, as all Lucidos work does
(ADR 0366). On macOS that is an idle-sleep assertion named after the workspace,
visible in `pmset -g assertions`. Lid close, an explicit Sleep or a dying
battery still sleep the Mac. So the upload survives a sleep anyway. The
resumable upload retries the step that lost its connection. A failed run starts
with how long the computer slept, for example "The computer slept for 13
minutes during this backup."

## Where each half is configured (do not mix these up)

Two Settings pages own two halves. Naming the wrong one is the most common way
this flow goes wrong:

| What | Where | What lives there |
|---|---|---|
| **The backup itself** | Settings → System → Backup | Provider dropdown, *Back up now*, the schedule, retention, the backup key (set up, verify, rotate), and a health card (last run, last cloud backup, staleness). The dropdown opens on the configured `backup_provider` and **writes** it: picking one there is the same act as `preferences(action="set", key="backup_provider", …)`. |
| **The provider account** | **Settings → Accounts** | The *Connected accounts* list. This is the ONLY place a Google / Dropbox account is connected, and the only place its OAuth app registration is stored. |

The Backup page has no account UI. When the selected provider has no connected
account, it shows a red line linking to Settings → Accounts. So:

- Never tell the user to "connect Dropbox in Settings → System → Backup". There
  is nothing to connect there.
- Setting `backup_provider` does NOT connect anything. Call `get_backup_status`
  afterwards: backups do not work until it reports the account connected.
- If it is not connected, connect it yourself with `connect_oauth_account`
  (see `system-knowhow/oauth-providers.md`), or send the user to
  Settings → Accounts. Do not report the setup as complete before then.

## What each provider's account needs

A connected account must also carry the scopes the backup uses. The Backup page
shows a missing scope as its own state (connected but not ready). It offers
**Grant access**, which re-runs the authorization with the right scopes.
A manual backup to a provider that is not ready is refused at once: `POST
/api/v1/backup` answers 409 with reason `provider-not-ready`.

**Both surfaces name the same missing scopes**: the page reads "<provider> is
missing the `files.metadata.read` permission", and `get_backup_status` lists them
on its `Provider:` line. Report them by name, not as "not granted". A grant one
scope short usually means the provider's own console does not enable that
permission. Pressing *Grant access* again changes nothing until the user fixes
that (see the Dropbox App Console rule below).

**Google Drive** needs `https://www.googleapis.com/auth/drive.file`. A Google
account connected for calendar or mail alone will not upload.

**Dropbox** needs four scopes, plus one extra step:

| Scope | Used for |
|---|---|
| `files.content.write` | Creating the backups folder, uploading, pruning old backups |
| `files.content.read` | Downloading an archive when restoring |
| `files.metadata.read` | Listing backups, which drives pruning and the health card |
| `account_info.read` | Naming the connected account |

The extra step: **the Permissions tab of the user's app in the Dropbox App
Console must permit each scope first**. An authorization request can only narrow
what the console allows, never widen it. And **enabling a permission there does
not change an account that is already connected**: the token keeps the scopes it
was issued with. So after a console change the user must reconnect (Settings →
Accounts, or *Grant access* on the Backup page). A token refresh will not do it.

So when a Dropbox backup fails with *"does not have the required scope
'files.content.write'"*, give both halves in order: enable the permissions in the
App Console, then reconnect. Ticking the box alone leaves the same error.

A Dropbox client registration also needs
`authorize_params: token_access_type=offline`. Without it the connection carries
no refresh token and stops working within hours. See
`system-knowhow/oauth-providers.md`.

## Reading status: `get_backup_status`

Call **`get_backup_status`** (read-only, no arguments) to report:

- the schedule + the **next** scheduled run (computed in the user's timezone),
- the provider and retention, **and whether that provider's account is
  connected** (the upload fails until it is, so treat "not connected" as
  "backups are not set up yet"),
- the **last** run with its **duration** and (on success) filename + size,
- a **recent run history** (start/finish/size for each; the durable record lives
  in the `BackupCompleted` / `BackupFailed` events),
- whether backups are **stale** (none recent).

Use it to answer "when's my next/last backup?", "how big/long are my backups?",
or to check before changing the schedule.

The **workspace picker** shows one line per workspace row: "Backed up 3h ago", or
a warning when the last good backup is stale, never happened, or was never set
up. The line goes quiet for a workspace that is not running. It answers "is my
data safe?" at a glance; `get_backup_status` holds the detail.

## Backup key

Each backup is sealed to the workspace's *backup recipient*, an age public key.
Only the matching **backup key** (`AGE-SECRET-KEY-…`) opens it. Lucidos mints
post-quantum hybrid keys (`AGE-SECRET-KEY-PQ-1…` / `age1pq1…`) by default and
also accepts classic X25519 keys (`AGE-SECRET-KEY-1…` / `age1…`). Lucidos never
stores the backup key, so nothing on this machine can open a backup.

- **Setup.** In Settings → System → Backup, the user creates a backup key.
  Lucidos shows it once, with Copy. Backups stay off until the user pastes the
  whole key back, which proves they saved it. A user who already has a backup
  key picks "Use my own age public key" instead. They paste its public key
  (`age1…`), with no paste-back. That step never takes the backup key itself.
- **Finding the public key.** Once set up, Settings → System → Backup shows the
  workspace's public key under Backup key, with Copy. So the user can seal a
  second workspace to the same backup key. For a key made with the `age` utility,
  `age-keygen -y key.txt` prints it.
- **Not set up.** With no backup key, a scheduled backup skips and the user gets
  a "Backups are not set up" notice. A manual backup is refused with the same
  message. Send the user to Settings → System → Backup. You cannot create the
  key for them: it must reach their hands and nobody else's.
- **Verify.** The user pastes the key to check it still matches. A notice
  suggests this once a year.
- **Rotate.** A new key pair, behind the same paste-back. New backups use it.
  Older backups still need the older key.
- **Lost key.** It **cannot be recovered**, and neither can the backups sealed
  to it. Tell the user to keep it in a password manager.
- **Opening a backup without Lucidos.** It is a standard age file:
  `age -d -i key.txt backup.age > backup.tar.zst`. Opening a post-quantum
  archive outside Lucidos requires `age` v1.3.0 or newer.

**Older workspaces.** Before age, each workspace had a base64 key that Lucidos
stored and showed in Settings, and archives ended in `.enc`. Such a workspace
keeps backing up with that key until the user sets up a backup key. A weekly
notice asks them to switch. The switch screen shows the old key one last time,
then Lucidos forgets it. Old `.enc` backups still need that old key.

## Restore

Restore is **not** an engine operation, and the agent does not do it. It
happens in the **workspace picker**: the gateway provisions a new workspace and
unpacks the archive into it. Point the user there. The picker takes a `.age`
backup with its backup key, or an older `.enc` backup with its base64 key.

A restore puts each pending change branch back into its repository, at the same
path. A branch that cannot come back, because that repository is missing or
already holds newer work on it, does not stop the restore. The picker lists it
as a warning, and the backup still holds it.

## A workspace that stopped after a switch to another Docker

This applies to a source install, where workspace databases live in Docker.
Each Docker program, such as Docker Desktop or Colima, keeps its own data. After
a switch, a workspace stops with "This workspace's data is in another Docker".
Nothing was deleted.

- **Go back:** switch to the earlier Docker and open the workspace again.
- **Move for good:** in the earlier Docker, open the workspace and make a backup.
  Switch Docker, then pick **Restore from backup** in the picker and enter a new
  name.
- **Move and keep the name:** in the earlier Docker, make the backup, then remove
  the workspace. Switch Docker and restore the backup under the old name. This
  works only when the new Docker has no database for that name. If the workspace
  ever ran in the new Docker, use a new name instead.
- **Remove it:** switch back to the earlier Docker first. Lucidos refuses to
  remove a workspace whose data is in another Docker.

"This workspace's database is missing from Docker" means that the Docker is the
same, but the database is gone. Restore the latest backup under a new name.

Both messages name a file, `<workspace>/.lucidos/database-migrated`. Deleting it
makes Lucidos accept what the current Docker has, or start with an empty
database. Suggest that only to a user who moved the data themselves, or who wants
to start empty.
