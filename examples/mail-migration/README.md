# Mail workflow compatibility transport

`broker_mail.py` adapts the small IMAP method subset used by audited Inbox,
triage and snapshot scripts to `lucidos mail`. It never connects to a mailbox,
reads a stored credential, or implements an authentication configuration store.
Install a copy beside each migrated entry point, retaining its existing location.
Account names must match accounts configured in the engine; verify names and
addresses before cutover. There is no default account or automatic account setup.

This transport applies to configured email accounts on supported macOS and Linux
packaged/source workspaces. It is not a general Python IMAP replacement. Consumers
outside the audited operation subset receive explicit errors. Windows is not a
shipped platform.

The compatibility layer pins each folder's UIDVALIDITY and accepts UIDs only after
a search in that epoch. Same-folder selections preserve that proof only when the
epoch is unchanged. Cached bare UIDs are refused. Exact Message-ID searches reject
ambiguity. Descending searches follow the broker cursor, with a 100-page bound;
narrow the search if that bound is reached. Failed searches never become successful
empty snapshots.

Message reads preserve MIME bytes, flags and the internal date,
so the consumer can retain its existing HTML, inline-image, attachment and cache
identity logic. All broker reads retain EXAMINE/BODY.PEEK semantics.

The adapter uses explicit destination moves without changing flags. Existing
consumer code remains responsible for deliberate mark-read-before-archive and
mark-unread-after-restore semantics. Failed moves require reconciliation before
retry, as described in [the broker contract](../../docs/mailbox-broker.md).

`unsupported_send` deliberately fails before any delivery. The audited send path
requires References, In-Reply-To, Answered, and provider-specific Sent filing.
Those requirements cannot currently be represented by the confirmed draft API.
Do not strip them and call a draft a sent message. Supported standalone drafts
can use `lucidos mail send` and the existing owner confirmation flow.

Prepare a migration as replacement files, original-file digests, rollback copies,
and an explicit manifest. Store private replacements as workspace artifacts,
never shipping fixtures.

Compare live files against the audited digests before cutover.
Stop owned triggers and the watcher, then back up scripts and state.
Check configured account mappings and proxy permissions, then install replacements in place.

Keep all cache, state, event and request-deduplication paths. Do not run a
staged entry point from the artifact directory: script-relative state would move.
IMAP IDLE consumers need an explicit status-polling replacement; missing UIDNEXT
must be reported as an error. No live cutover is performed by this example.

Run the sanitized transport fixtures with:

```sh
python3 -m unittest discover -s examples/mail-migration -v
```

Include a disposable CLI fixture harness with each private migration bundle.
Exercise its actual entry points, MIME snapshots, Message-ID wrapping, cache
identity, request deduplication, send refusal and state paths before cutover.
Keep that workspace-specific harness beside the private replacement files.
After cutover, verify read-only synchronization before enabling deliberate mutations.

A script rollback cannot restore raw credential injection: old scripts require
the old engine boundary too. Prefer pausing affected workflows over enabling a
raw-access bypass. Retain mail data and ledgers throughout rollback.
