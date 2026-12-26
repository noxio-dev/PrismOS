#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""icons.py SRC DST: an SVG icon theme as PNG.

PrismOS has no SVG loader (librsvg), so the pictures are drawn on the host, at
the size their directory is named after (up to 64).  A symbolic icon, which GTK
recolours, becomes the NAME.symbolic.png that GTK reads without SVG.
"""
import os
import re
import shutil
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

SIZES = {"16", "22", "24", "32", "48", "64"}
SYMBOLIC = "32"     # drawn once, GTK scales it


def draw(job):
    src, dst, size = job
    if size == "symbolic":
        cmd = ["gtk-encode-symbolic-svg", "-o", os.path.dirname(dst), src, f"{SYMBOLIC}x{SYMBOLIC}"]
    else:
        cmd = ["rsvg-convert", "-w", size, "-h", size, "-o", dst, src]
    r = subprocess.run(cmd, capture_output=True, text=True)
    return None if r.returncode == 0 and os.path.exists(dst) else f"{src}: {r.stderr.strip()}"


def main():
    src, dst = sys.argv[1:3]
    shutil.rmtree(dst, ignore_errors=True)
    jobs, links = [], []
    for ctx in sorted(os.listdir(src)):
        for size in sorted(os.listdir(f"{src}/{ctx}")) if os.path.isdir(f"{src}/{ctx}") else []:
            if size not in SIZES and size != "symbolic":
                continue
            ext = ".symbolic.png" if size == "symbolic" else ".png"
            os.makedirs(f"{dst}/{ctx}/{size}")
            for f in sorted(os.listdir(f"{src}/{ctx}/{size}")):
                path, name = f"{src}/{ctx}/{size}/{f}", f.removesuffix(".svg")
                if name == f or not os.path.exists(path):
                    continue
                if size == "symbolic" and not name.endswith("-symbolic"):
                    continue
                out = f"{dst}/{ctx}/{size}/{name}{ext}"
                if os.path.islink(path):
                    links.append((os.readlink(path).removesuffix(".svg") + ext, out))
                else:
                    jobs.append((path, out, size))
    with ThreadPoolExecutor(os.cpu_count()) as pool:
        bad = [e for e in pool.map(draw, jobs) if e]
    for target, out in links:
        os.symlink(target, out)
    # a link may lead to a picture that was not kept, directly or not
    while dead := [o for _, o in links if os.path.islink(o) and not os.path.exists(o)]:
        for o in dead:
            os.unlink(o)
    with open(f"{src}/index.theme") as f:
        index = f.read()
    dirs = re.search(r"^Directories=(.*)$", index, re.M).group(1)
    kept = [d for d in dirs.split(",") if d and os.path.isdir(f"{dst}/{d}")]
    with open(f"{dst}/index.theme", "w") as f:
        f.write(index.replace(dirs, ",".join(kept)))
    print(f"{len(jobs) - len(bad)} icons, {sum(os.path.exists(o) for _, o in links)} aliases")
    if bad:
        print(*bad[:10], sep="\n", file=sys.stderr)
        sys.exit(f"{len(bad)} icons could not be drawn")


main()
