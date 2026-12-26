# Mailbox broker

General scripts use `POST /api/v1/email/mailbox` through the normal attributed
Lucidos client. The body has an `account` name and an `operation` object.
Accounts, endpoints, passwords and linked OAuth refresh stay engine-owned.
Unknown fields, authentication overrides and `send` are refused.
Sending continues through the existing draft and owner confirmation flow.

```json
{
  "account": "demo",
  "operation": { "action": "list", "folder": "INBOX", "limit": 20 }
}
```

Operations:

| Action | Fields | Result |
| --- | --- | --- |
| `folders` | none | `folders`: Unicode names, delimiter and special-use attributes |
| `status` | `folder` | `exists`, `uid_next`, `uid_validity` |
| `list` | `folder`, optional `limit`, `search`, `before_uid`, `uid_validity` | `messages`, `next_before_uid`, `uid_validity` |
| `read` | `folder`, `message` | Full `message` with attachment metadata and flags |
| `attachment` | `folder`, `message`, `index` | `attachment`: filename, MIME type and standard base64 data |
| `set-seen` | `folder`, `message`, `seen` | Verified UID and read flag |
| `move` | `folder`, `message`, `destination` | Source UID and destination folder |

Every message operation requires an explicit source folder. A `message` is
either `{"kind":"message-id","message_id":"<id@example.com>"}` or
`{"kind":"uid","uid":42,"uid_validity":7}`. Message-ID lookup is exact
and rejects duplicates. UIDs are valid only in the returned folder and epoch.
A UIDVALIDITY change requires a fresh listing; never reuse a cached bare UID.

`destination` is `{"kind":"archive"}`, `{"kind":"trash"}`,
`{"kind":"inbox"}` or `{"kind":"folder","name":"Projects"}`.
Archive and trash require a unique server-advertised special-use folder.
When one is missing or ambiguous, specify a folder explicitly. Restore is
a move from the explicit archive/trash folder to the inbox or another folder.
Moves preserve read flags. `set-seen` changes only the requested message.

List defaults to 20 messages, with a maximum of 100, newest UID first.
Continue using `next_before_uid` as `before_uid` and the returned
`uid_validity`. A null cursor ends the listing. Search accepts IMAP search
criteria and defaults to `UNDELETED`. Unsupported server search encodings
fail explicitly.

Listings return header metadata, flags and a preview from
at most 64 KiB per message. Read and attachment fetches allow up to 25 MiB
per message. Use separate reads to retrieve full bodies and attachments.

Reads use EXAMINE and BODY.PEEK and preserve flags. Full reads also return
`message.raw_base64` (the original MIME bytes, standard base64, under the same
25 MiB fetch limit) and `message.internal_date` (RFC 3339 or null). These let
workflow adapters preserve HTML, inline images, original headers and message
cache identities without interpreting the normalized summary as the original
mail. List responses omit the full MIME payload. Treat the MIME payload as
private mail content; do not put it in events or git-tracked snapshots.
See [the compatibility transport](../examples/mail-migration/README.md) for
migration constraints and sanitized fixtures.

Operations have a 120-second IMAP deadline, following the existing bounded
OAuth refresh. Errors return an `error` field rather than an empty success.
Server authentication error text is suppressed so it cannot echo credentials.
Mailbox mutations emit `EmailMailboxChanged` with caller attribution and
operation metadata, without message contents.

MOVE is used when supported. The fallback requires UIDPLUS, copies first,
marks only that source UID deleted, then UID-expunges only it. A server with
neither capability is refused before copying or flagging. Global EXPUNGE and
CLOSE are never used. A failed or timed-out move may have partly completed:
reconcile both folders by Message-ID before retrying, since blind retries can
duplicate a copied message. A read can be retried; recheck UIDVALIDITY first.

The generated `lucidos mail` commands call `POST /api/v1/email/mail/<verb>`
with flat typed arguments, using the normal attribution client and a 130-second
client deadline. `sync` maps to list, `folder` to status, `find` to list with
required search, `seen`/`unread` to set-seen, and archive/trash/restore to scoped
moves. Archive/trash accept an optional explicit `destination` folder string.
The structured broker route above remains available for explicit move targets.
See `system-knowhow/lucidos-cli.md` for invocation examples.

`POST /api/v1/email/mail/send` validates a draft and opens the existing
`EmailConfirmRequested` form in the authenticated source thread. It never sends,
even when account confirmation is disabled.

The response is
`{"status":"awaiting-confirmation","sent":false,"request_id":"..."}`.
Only the existing owner confirmation endpoint performs the send. A threadless
caller is refused. Unknown fields (including authentication, thread routing,
and unsupported send options) fail. Script code must distinguish a draft from
a delivery result. The chat read/list/attachment tools use the same mailbox
service; their UID operations require UIDVALIDITY from the listing.
