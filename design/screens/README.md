# Screens

One spec per screen. Template:

```
# <Screen name> (desktop | Android | both)
Purpose: one sentence.
ndm-view data: the fields/models it renders.
Layout: regions and their order.
States: empty · loading · normal · error · offline device · long text.
Actions: what the person can do, keyboard shortcuts (desktop), gestures (Android).
Accessibility: focus order, screen reader labels, announcements.
Differences between platforms.
```

## Screens to specify (UX weeks 5–10)

| Screen | Desktop | Android |
|---|---|---|
| Downloads list (all devices) | Main window: sidebar + list + details pane | Home: list with filter chips |
| Download details | Right pane: piece map, sources, devices, receipt, hashes | Full screen |
| Add download | Dialog | Bottom sheet (also from share sheet) |
| Devices | Settings page: paired devices, roles, pair new | Screen |
| Pair a device | Dialog with QR | Camera scanner + confirm code |
| Agents | Settings page: connected agents, policy, activity | Not on Android |
| Settings | Window with sections from the `ndm-view` settings schema | Screen with sections |
| Tray menu / Quick Settings tile | Tray menu | QS tile + notification actions |

## Mockups

First-pass mockups of the main desktop window and the Android home screen: see the Screen mockups link in [../README.md](../README.md).
