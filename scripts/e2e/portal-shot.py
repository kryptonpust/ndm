#!/usr/bin/env python3
"""Take a full-screen screenshot through xdg-desktop-portal; prints the file URI."""
import sys, random
from gi.repository import Gio, GLib
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
token = "ndm%d" % random.randint(1, 10**6)
sender = bus.get_unique_name()[1:].replace(".", "_")
path = f"/org/freedesktop/portal/desktop/request/{sender}/{token}"
loop = GLib.MainLoop(); out = {}
def on_resp(conn, s, p, i, sig, params):
    code, res = params.unpack(); out["code"] = code; out["uri"] = res.get("uri"); loop.quit()
bus.signal_subscribe("org.freedesktop.portal.Desktop", "org.freedesktop.portal.Request", "Response", path, None, 0, on_resp)
opts = ({"handle_token": GLib.Variant("s", token), "interactive": GLib.Variant("b", False)})
bus.call_sync("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Screenshot",
              "Screenshot", GLib.Variant("(sa{sv})", ("", opts)), None, 0, -1, None)
GLib.timeout_add_seconds(int(sys.argv[1]) if len(sys.argv) > 1 else 60, loop.quit)
loop.run()
print(out.get("code"), out.get("uri"))
