# 0931: Disposable services resume a released scope and admit scope-local product routes

- **Status**: Accepted
- **Date**: 2026-12-24
- **Amends**: [0702](0702-disposable-packaged-service.md)
- **Amended by**: [0934](0934-picker-client-logs-go-to-the-gateway-log.md)

## Context

The 0.70.1 QA run could not check access, recovery or first use in the
disposable package. The gateway served the picker document with 200, then
refused every asset, the manifest and the session read with 403. The page
showed **Tap to retry**. The packaged smoke test passed anyway, because it
never loaded what the document names.

ADR 0702 admitted only creation, listing and boot callbacks. That left no
pairing, revocation, approvals, restore or engine restart to test. It also
claimed storage once, so no supported path could restart the same state.

## Decision

The disposable boundary admits **scope-local product routes**, and a
disposable service can **resume a scope its supervisor released**.

- **Picker bundle.** GET and HEAD on `/~/<rest>`, except `api/`, `updates`
  and `remote-client`, with no dot segment and no `%`.
- **Gateway API.** An exact table of method and path pairs in
  `lucidos-gateway-base::disposable`. An `:id` segment matches one segment
  of `[A-Za-z0-9_-]`. Everything else under `/~/` stays refused. The table
  covers:
  - session, device pairing and revocation, and pairing requests
  - device names: the directory engines read, rename and the engine's import
  - approval keys
  - restore uploads, restore and restore status
  - trash listing, gateway status and workspace restart
  - the badge and slowness reads the workspace shell makes
  - the remote workspace listing
  - the picker's client log posts (ADR 0934)
- **Still refused, though the UI asks.** These reads stay in the
  host-reaching table, so their Settings sections show a load error:
  - the remote gateway list in Settings → Devices
  - paired gateways, tailnet status, network configuration, TLS and the
    external address in Settings → Access
  - the update check
- **Resume.** `Lucidos --disposable-resume <root> <port>` reopens a scope.
  - The supervisor writes a `released` marker only after a requested stop
    whose process group and Postgres are verifiably gone.
  - The controller names a requested stop, or its own expiry, with one byte
    on the lifetime pipe. A bare EOF is controller loss. Only the stop byte
    can release the scope.
  - A new supervisor consumes that marker once by renaming it, then records
    itself as the scope's supervisor.
  - It passes `--disposable-resume <root>` to the gateway. The gateway's
    resume claim needs the consumed release and that new supervisor as its
    parent.
  - Plain `--disposable` still needs fresh storage.

Normal authentication still runs after the boundary. Admission grants
nothing on its own.

## Rationale

The boundary exists to keep a test package from reaching the host: other
gateways, installs, updates, network configuration and external directories.
Pairing a browser, answering an approval or restoring an archive into the
scope reaches none of those. Refusing them made the package untestable
without making it safer.

An exact table keeps the deny-by-default shape. A new route stays refused
until someone adds it on purpose.

A release written only after verified cleanup makes resume safe. A live,
crashed, expired or foreign scope has no release, so it cannot be reopened.
The rename makes one resumer win even when several race.

## Consequences

- Host-reaching routes stay refused, and a table test pins them:
  - adopt, reload, updates and the release check
  - remote gateways, remote workspace mutations and workspace calls
  - installs, workspace location, network and external address
  - desktop client, update relay, engine-build switch and snapshot restore
  - the gateway protocol
- A router test proves that an unpaired caller gets 401 on each admitted
  mutation, with no device, upload or registry change.
- The packaged harness can drive the real picker, pair devices, approve,
  revoke, restart and restore inside one scope.
- The persistent gateway is unchanged. Only the disposable role consults
  this table.
- A scope that failed to stop cleanly can never be resumed. The harness
  keeps it for diagnostics, as before.

## Alternatives considered

- **Admit all of `/~/` and lean on authentication.** Authentication answers
  "who", not "where". A paired device could still reach host routes such
  as installs or remote gateways. The boundary must keep answering "where".
- **A prefix allow-list such as `auth/*`.** It would silently admit future
  host-reaching routes under a familiar prefix, such as gateway pairing.
- **Resume by relaxing the fresh-storage claim.** It would let a crashed or
  live scope be adopted, which ADR 0702 refuses on purpose.
- **Seed state through the API instead of resuming.** It tests the seeding
  path, not the restart a user goes through.
