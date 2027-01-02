# Use Lucidos from your phone

Answer an agent's question or permission request without going back to your desk. Setup takes about ten minutes. Your phone connects to the machine running Lucidos. Lucidos does not run a relay.

## Give your phone a trusted HTTPS address

Browsers require a secure origin for web push and app installation. A bare `--bind all` gives you an HTTP address, which can load Lucidos but cannot install the app or receive push.

**Recommended: Tailscale.** Join the same tailnet on the machine running Lucidos and on your phone. On the host, open **Settings → Access → Tailscale (recommended)** and use **Expose** if available. If you prefer the terminal, run this on the host. Replace `5252` if your gateway uses another port.

```bash
tailscale serve --bg 5252
```

This gives you a private HTTPS address on your tailnet. It does not publish Lucidos to the internet.

If you do not use Tailscale, see [remote access in the Quickstart](quickstart.md#install) for these options:

- Serve HTTPS directly with a certificate your phone trusts.
- Put Lucidos behind your own HTTPS reverse proxy. Set **Settings → Access → External address** so pairing codes use that address.
- If your phone already connects to another Lucidos gateway, pair the gateways. Your phone still needs trusted HTTPS to the gateway it opens.

## Pair your phone and install the app

1. On a paired device, open **Settings → Access → Pair a device → Create a pairing code**.
2. Scan the QR code with your phone. You can also open the displayed address on your phone and enter the eight-digit code. The code expires after five minutes.
3. Install Lucidos to your home screen:

   - **iPhone:** Open Lucidos in Safari, tap **Share**, choose **Add to Home Screen**, then tap **Add**. Launch Lucidos from the new icon. On iOS, push requires the home-screen app.
   - **Android:** Open Lucidos in Chrome. From the browser menu, choose **Install app** or **Add to Home screen**.

## Get notified when an agent needs you

1. On your phone, open **Settings → Appearance & Behavior → Notifications → Push notifications** and turn on push. Allow notifications when the browser asks.
2. When Lucidos offers **Notify When Needed**, choose **Set it up**, then confirm the plugin install. The offer adds the official Lucidos marketplace first if the workspace has none.

**Notify When Needed** registers its trigger on install. It pushes a link to the thread when Lucidos or a coding agent waits on a question, permission, credential or MCP consent. It also notifies you when a turn fails with an error.

Turning on push registers your device. It does not install the plugin by itself. If you skip the offer, choose **Set up** under **Settings → Appearance & Behavior → Notifications** later. You can also install it from **Plugins**: choose **Add the official Lucidos marketplace** if needed, find **Notify When Needed**, and choose **Install**. Set it up in each workspace where you want these notifications. If you want your own notification rules, ask the Lucidos Agent to create a custom trigger instead.

## Answer from your phone

Tap the notification to open the thread. Answer a question card or review the action on a permission card before deciding whether to allow it.

The first time you approve a permission in a browser session, you may see **Confirm approval session**. Verify with a passkey or use a one-time confirmation code. To confirm the code, follow the dialog's instructions on the host or in **Settings → Devices** on another confirmed device.

You can also open the thread's **Diff** or [start another coding-agent thread](run-a-coding-agent.md).
