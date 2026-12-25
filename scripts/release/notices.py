#!/usr/bin/env python3
"""Writes the licence texts that go with each app: NDM's own and those of everything in it.

    python3 scripts/release/notices.py           write both files
    python3 scripts/release/notices.py --check   fail if they are out of date

Run it after a change of dependencies. For the Android app, also bring
apps/android/libraries.txt up to date (its first lines say how).
"""
import collections
import json
import os
import re
import subprocess
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "../.."))
DESKTOP = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "x86_64-pc-windows-msvc",
           "x86_64-apple-darwin", "aarch64-apple-darwin"]
ANDROID = ["aarch64-linux-android", "armv7-linux-androideabi", "x86_64-linux-android"]
LINE = "=" * 80


def read(path):
    with open(path if os.path.isabs(path) else os.path.join(ROOT, path), encoding="utf-8", errors="replace") as f:
        return f.read().replace("\r\n", "\n").strip("\n")


def crates(roots, targets):
    """The crates that end up in the programs: neither build tools nor tests."""
    found = {}
    for target in targets:
        out = subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked", "--offline",
                              "--filter-platform", target], cwd=ROOT, capture_output=True, check=True)
        meta = json.loads(out.stdout)
        packages = {p["id"]: p for p in meta["packages"]}
        nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
        todo = [i for i, p in packages.items() if p["name"] in roots and not p["source"]]
        seen = set()
        while todo:
            i = todo.pop()
            if i in seen:
                continue
            seen.add(i)
            if packages[i]["source"]:
                found[i] = packages[i]
            todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    return sorted(found.values(), key=lambda p: (p["name"], p["version"]))


def texts(package):
    base = os.path.dirname(package["manifest_path"])
    names = {f for f in os.listdir(base)
             if re.match(r"(?i)(licen[cs]e|copying|notice|copyright|unlicense)", f)
             and os.path.isfile(os.path.join(base, f)) and not f.endswith((".rs", ".toml", ".html"))}
    if package["license_file"]:
        names.add(package["license_file"])
    return [read(os.path.join(base, n)) for n in sorted(names)]


def notices(packages, others):
    apache = read(os.path.join(ROOT, "scripts/release/licences/Apache-2.0.txt"))
    mpl = read(os.path.join(ROOT, "scripts/release/licences/MPL-2.0.txt"))
    mit = read(os.path.join(ROOT, "scripts/release/licences/MIT.txt"))
    plain = lambda t: re.sub(r"\W+", " ", t).strip().lower()
    apache_body = plain(apache.split("END OF TERMS")[0])
    by_text = collections.OrderedDict()
    listing, bare = [], []
    for p in packages:
        name = f'{p["name"]} {p["version"]}'
        where = p["repository"] or f'https://crates.io/crates/{p["name"]}'
        listing.append(f'{name}  {p["license"] or "see its text below"}  {where}')
        found = texts(p)
        if not found:
            bare.append(f'{name}: {", ".join(p["authors"]) or "its authors"}')
        for t in found:
            t = apache if plain(t).startswith(apache_body[:2000]) and apache_body[-1500:] in plain(t) else t
            t = mpl if plain(t)[:3000] == plain(mpl)[:3000] else t
            by_text.setdefault(plain(t), (t, []))[1].append(name)
    out = [LINE, "WHAT NDM CONTAINS BY OTHERS", LINE, "",
           "Each keeps its own licence, given in full further below. The source of each crate is at",
           "the address beside it and at https://crates.io.", "", *listing]
    if others:
        out += ["", "Libraries for Android (https://maven.google.com, https://repo1.maven.org/maven2):", "", *others]
    if bare:
        out += ["", LINE, "Without a licence file of their own, by:", "", *bare, "",
                "Where a licence offered is MIT, its text is:", "", mit]
    for t in (apache, mpl):
        by_text.setdefault(plain(t), (t, []))
    for t, names in by_text.values():
        who = ", ".join(names) or "the parts above that name this licence"
        out += ["", LINE, who, LINE, "", t]
    return out


def fonts_and_icons():
    return [LINE, "Geist, the typeface", LINE, "", read("packaging/OFL-Geist.txt"), "",
            LINE, "Lucide, the icons", LINE, "", read("crates/ndm-desktop/assets/icons/LICENSE-LUCIDE"), ""]


def write(path, parts):
    text = "\n".join(line.rstrip() for part in parts for line in part.split("\n")) + "\n"
    full = os.path.join(ROOT, path)
    if "--check" in sys.argv:
        if not os.path.exists(full) or read(full) != text.strip("\n"):
            sys.exit(f"{path} is out of date: run scripts/release/notices.py")
        return
    os.makedirs(os.path.dirname(full), exist_ok=True)
    with open(full, "w", encoding="utf-8") as f:
        f.write(text)
    print(f"{path}: {len(text) // 1024} KB")


def head(exception):
    out = ["NDM, the Naive Download Manager", "Copyright (C) 2026 The NDM authors", "",
           "This program is free software: you can redistribute it and/or modify it under the terms",
           "of the GNU General Public License, version 3, as published by the Free Software",
           "Foundation. It comes WITHOUT ANY WARRANTY; without even the implied warranty of",
           "MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. The licence follows, then those",
           "of the parts made by others.", ""]
    if exception:
        permission = re.findall(r"^> ?(.*)$", read("LICENSE-EXCEPTION.md"), re.M)
        out += [*permission, ""]
    return [*out, LINE, "", read("LICENSE"), ""]


write("packaging/licences.txt",
      head(False) + fonts_and_icons() + notices(crates({"ndm-desktop", "ndm-cli"}, DESKTOP), []))
libraries = [l for l in read("apps/android/libraries.txt").split("\n") if not l.startswith("#")]
write("apps/android/app/src/main/assets/licences.txt",
      head(True) + fonts_and_icons() + notices(crates({"ndm-ffi"}, ANDROID), libraries))
