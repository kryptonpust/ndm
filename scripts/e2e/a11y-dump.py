#!/usr/bin/env python3
"""Dump the AT-SPI tree of the running spike (what Orca would see). Runs."""
import sys
import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi

desktop = Atspi.get_desktop(0)
apps = [desktop.get_child_at_index(i) for i in range(desktop.get_child_count())]
print("apps on a11y bus:", [a.get_name() for a in apps if a])
target = next((a for a in apps if a and ("ndm" in (a.get_name() or "").lower())), None)
if not target:
    print("NDM app not found on the AT-SPI bus")
    sys.exit(1)

counts = {}
samples = []


def walk(node, depth):
    role = node.get_role_name()
    counts[role] = counts.get(role, 0) + 1
    if len(samples) < 40 and (depth <= 3 or role in ("list item", "heading")):
        samples.append("  " * depth + f"{role}: {node.get_name()!r}")
    n = node.get_child_count()
    for i in range(min(n, 60)):
        c = node.get_child_at_index(i)
        if c:
            walk(c, depth + 1)


walk(target, 0)
print("\n".join(samples))
print("role counts (children capped at 60 per node):", counts)
