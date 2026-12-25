# Flows

The flows to map in UX weeks 1–4. Each gets its own file with a Mermaid diagram and notes per step (what the person sees, what can go wrong, the copy).

| Flow | File | Covers |
|---|---|---|
| Add a download | `add-download.md` | Paste/share/browser capture → name and folder → start; duplicate detection ("You already have this file") |
| Failure and repair | `failure-repair.md` | Expired link, hash mismatch, disk full, server refuses ranges — each with its fix |
| Pair a device | `pair-device.md` | QR on desktop → scan on phone → compare code → approve; typed-code fallback; remove a lost device |
| Use all my devices | `cooperative-download.md` | Offer, which devices join and why, honest "won't be faster" message, progress per device |
| Send to phone | `send-to-phone.md` | From the PC; phone picks it up when opened or on its periodic check |
| Agent policy | `agent-policy.md` | Connecting an agent (MCP), setting allowed hosts/size/folders, reviewing what an agent downloaded |

## Example: add a download (draft)

```mermaid
flowchart LR
  A[Link arrives<br/>paste · share sheet · browser · agent] --> B{Already have it?}
  B -- yes, file unchanged --> C[Show existing file<br/>'You already have this']
  B -- no --> D[Resolve: name, size, can resume?]
  D --> E{Needs a decision?}
  E -- no --> F[Start in default folder]
  E -- yes: big on mobile data,<br/>several devices available --> G[Ask once, remember choice]
  G --> F
  F --> H[Row appears in list<br/>Downloading]
```
