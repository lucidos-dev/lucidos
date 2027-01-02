# 0887: Offer Notify When Needed after push opt-in; never seed a trigger

- **Status**: Accepted
- **Date**: 2026-12-11

## Context

Turning on push registers a device in the workspace. It does not create a
trigger for agent questions, permission requests, or errors.

## Decision

After push is enabled on the current device, offer to set up **Notify When
Needed** from the official marketplace. Use the existing install confirmation
panel. Never seed a trigger or install a plugin without consent.

## Rationale

Push permission lets Lucidos deliver notifications. It does not say which
notifications the user wants. Asking at push opt-in makes the common setup
visible without overriding a workspace's own triggers.

## Consequences

- Skip the offer if the plugin is installed or a trigger already listens for
  `UserQuestionAsked`. Skip it after a recorded workspace decline, too.
- Users can still select **Set up** under **Settings → Notifications**.
- Register the official marketplace only when needed and after a user action.
  A plugin with the same ID in another marketplace is not a substitute.
- Setup failures do not undo push or count as a decline.

## Alternatives considered

- Seed a trigger on push opt-in: this may duplicate a workspace's own rules
  and bypasses consent to the trigger.
- Offer at device pairing: pairing does not enable push.
- Leave setup to a manual trigger: users who turn on push may never find out
  why no agent notifications arrive.
