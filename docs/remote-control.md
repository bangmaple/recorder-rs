# Remote control (phone web page and MCP over the network)

Lets you use the recorder from your phone, or lets an MCP client on another computer use it, through your own [Tailscale](https://tailscale.com) network. No server of ours is involved. The rules for agents (what they can do, the clicks they need) are those of [mcp.md](mcp.md).

Both switches are off by default. With both off there is no listener and no extra thread.

**Never port-forward this, never put it behind a public reverse proxy and never use Tailscale Funnel.** The recorder listens on `127.0.0.1` only; `tailscale serve`, which stays inside your tailnet, is the only supported way in.

## Set up

1. Install Tailscale on the PC and on the phone, signed in to the same account. Turn on MagicDNS and HTTPS certificates in the Tailscale admin console. The certificates put the PC's name and your tailnet name in a public certificate log.
2. In the app open **Agents**, then **Remote access**. Enter the PC's Tailscale name (it ends in `.ts.net`) and keep or change the port (default 8765).
3. Turn on **Phone web page**, **MCP over network**, or both.
4. On the PC run the command the page shows: `tailscale serve --bg 8765`.

While it listens, the window shows **Phone access on**.

## Pair a phone

1. Click **Pair a phone** and scan the QR code with the phone. It works once, for 2 minutes. Anyone who sees the code can use it, so do not share your screen with it.
2. The PC asks `Pair "<name>"? Code 1234`. The name is whatever the phone sent. **Allow only if your phone shows the same four digits.** Only a mouse click allows.
3. The phone is listed under **Paired devices**. It cannot start a recording until you turn on **May start recording** for it.

The phone can see whether the PC is recording, stop a recording (any recording, also yours), list recordings by name and change the listed settings. With **May start recording** it can start a full screen recording. It cannot open, export, delete or download files. So does any settings change that would capture more (turning on the microphone, webcam or system sound, another microphone or recording mode).

A phone start is refused when the PC cannot show the recording strip, or while the screen is locked. A running phone recording is stopped and saved when the screen locks.

## MCP over the network

Turn on **MCP over network**, click **New MCP token**, and copy the token (shown once). On the other computer:

```
claude mcp add --transport http recorder https://<pc-name>.<tailnet>.ts.net/mcp --header "Authorization: Bearer <token>"
```

The client must accept a fixed bearer header. Starting and deleting still need your click on the PC.

## Revoke

- **Remove** next to a device, or **Remove all** (also forgets which Tailscale account is the owner).
- Turn a switch off: it applies to the next request and closes an open question.
- A device unused for 30 days is removed.
- A lost phone: also remove it from your tailnet in the Tailscale admin console.

The PC stores only hashes of the tokens, in `remote.json` in the same folder as the MCP token (see [mcp.md](mcp.md)). Actions that change something are written to the activity log on the Agents page.

## Not checked on real devices yet

- [ ] The `Host` header `tailscale serve` forwards is accepted.
- [ ] Pairing from a real phone.
- [ ] Which MCP clients accept a static bearer header.
- [ ] A phone start on Windows: strip visible, not in the video.
- [ ] A start with the screen locked is refused; a running phone recording stops when the screen locks.
- [ ] No dropped frames in a 5 minute 60 fps recording while the phone page is open.
