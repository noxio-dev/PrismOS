#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
prkg on PrismOS, under QEMU: it makes packages there, and installs Meson and
Ninja from a package made here.

    tests/prkg_on_prismos_test.py build/prismos-dev.img [qemu]

FROM=build/selfbase: the package of the Meson and Ninja that PrismOS compiled.
SITE=https://...: also asks this server for its list, over HTTPS.
ALL=build/prkgs: every package of that directory instead, over the image's own
files; the machine then reboots on them, with XFCE.
"""
import os
import functools
import http.server
import re
import subprocess
import sys
import tempfile
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from rustc_test import run                           # noqa: E402

REPO = os.path.dirname(HERE)
SCRIPT = """#!/bin/sh
set -x
fail() { echo "prkg: FAILED: $1"; echo "prkg: the end"; exit 1; }
cd /root && rm -rf t && mkdir -p t/a/usr/bin t/a/etc t/b/usr/share/b t/repo && cd t
printf '#!/bin/sh\\ncat /usr/share/b/word\\n' > a/usr/bin/say-word; chmod 755 a/usr/bin/say-word
echo one > a/etc/say.conf; echo hello > b/usr/share/b/word
prkg build a --name a --version 1.0-1 --depends 'b>=2' -o repo || fail build
prkg build b --name b --version 2.1-1 -o repo && prkg index repo || fail index
echo "repo /root/t/repo" > /etc/prkg.conf
prkg update && prkg install a || fail install
[ "$(say-word)" = hello ] || fail run
prkg check && [ "$(prkg owner /bin/say-word)" = a ] || fail check
prkg remove b && fail "removed what a needs"
echo mine > /etc/say.conf
prkg remove a b || fail remove
[ ! -e /usr/bin/say-word ] && [ ! -e /usr/share/b ] && [ "$(cat /etc/say.conf)" = mine ] || fail left

echo "repo /root/packages" > /etc/prkg.conf
prkg update || fail update
prkg search ninja | grep meson || fail search
# the dev image has them already, in no package: a file that differs is not replaced
echo changed >> /usr/bin/ninja
prkg install meson && fail "replaced a file of the image"
time prkg install --overwrite meson || fail "install meson"
time prkg check meson || fail "check meson"
ninja --version && meson --version || fail "run them"
prkg list

# the same from a web server, here the host's
prkg remove meson && cat /root/web.conf > /etc/prkg.conf && prkg update || fail "update from the web"
time prkg install meson && prkg check meson && ninja --version || fail "install from the web"
sed "s/ [^ ]*$/ $(printf %064d 1)/" /root/web.conf > /etc/prkg.conf
prkg update && fail "took another key"
# HTTPS and its certificates: a real server, that lacks the file
[ -z "@SITE@" ] || { echo "repo @SITE@ $(cut -d' ' -f3 /root/web.conf)" > /etc/prkg.conf; prkg update 2>&1 | tee /tmp/https; grep -E '404|signature|packages' /tmp/https || fail https; }
grep -E 'MemFree|OomKills' /proc/meminfo
echo "prkg: all" "is well"
echo "prkg: the end"
"""

ALL = """#!/bin/sh
cd /root; echo "before: $(uname -v)"
echo "repo /root/packages" > /etc/prkg.conf
rm -rf /usr/lib/rustlib  # the image's std has other names: rustc would find two
time prkg update && names=$(ls packages | sed -n 's/-[0-9][^-]*-[0-9]*-x86_64.prkg$//p') &&
time prkg install --overwrite $names && prkg check $names && echo "all: installed" $(prkg list | wc -l) || { echo "prkg: FAILED"; df -h /; echo "prkg: the end"; exit 1; }
df -h /; sync; reboot; sleep 60
"""
AGAIN = """#!/bin/sh
echo "after: $(uname -v)"
cd /root; printf '#include <iostream>\\nint main() { std::cout << "C++ " << 6 * 7 << std::endl; }\\n' > t.cpp
echo 'fn main() { println!("Rust {}", 6 * 7); }' > r.rs
sleep 25; export DISPLAY=:0
ok() { echo "== $*"; "$@" < /dev/null > /tmp/out 2>&1; r=$?; head -n 1 /tmp/out; [ $r = 0 ] && echo "works: $1" || { echo "BROKEN: $* ($r)"; tail -n 3 /tmp/out; }; }
ok g++ t.cpp -o t; ok ./t; ok rustc r.rs; ok ./r; ok cxxtest; ok hello-dyn; ok dltest
for p in busybox bash make patch pkg-config python3 git meson ninja cmake m4 bison flex perl gcc as ld rustc cargo curl nano htop btop coreutils find diff \\
    xfce4-panel xfwm4 thunar xfce4-terminal mousepad xterm feh; do
    case $p in busybox) ok busybox true;; perl) ok perl -v;; feh) ok feh --version;; xterm) ok xterm -version;; *) ok $p --version;; esac; done
ok ssh -V; ok mke2fs -V; ok xorriso -version
ok xdpyinfo; ok setxkbmap -query
for p in Xorg xfwm4 xfce4-panel; do pidof $p > /dev/null && echo "works: $p runs" || echo "BROKEN: $p does not run"; done
grep -E 'MemFree|OomKills' /proc/meminfo
echo "prkg: the" end
"""


def tool():
    """The prkg of the sources: the image may have an older one."""
    with open(os.path.join(REPO, "tools", "prkg.py")) as f:
        return f.read()


def everything(repo):
    files = {"usr/bin/again": AGAIN, "usr/bin/prkg": tool()}
    for name in os.listdir(repo):
        with open(os.path.join(repo, name), "rb") as f:
            files["root/packages/" + name] = f.read()
    os.environ.setdefault("DEV_ROOT_SIZE", "6144")
    os.environ.setdefault("TEST_TIMEOUT", "400")
    text, missing = run(sys.argv, "ninja", ALL, files, "prkg: the end", steps=[
        ("Welcome to PrismOS", "again\r", 3, 2)])  # not the prompt: it comes back while the machine stops
    n = sum(f.endswith(".prkg") for f in files)
    old, new = (re.search(w + r": (#\d+ [^\r\n]*)", text) for w in ("before", "after"))
    broken = re.findall(r"BROKEN: [^\r\n]*", text)
    if missing or "all: installed %d" % n not in text or not new or old[1] == new[1] or broken:
        sys.exit("\nFAIL: the packages on PrismOS\n" + "\n".join(broken))
    print("\n%d packages installed on PrismOS, which booted on them: %d programs work, %s" % (n, text.count("works: "), new[1]))


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    if os.environ.get("ALL"):
        return everything(os.environ["ALL"])
    os.environ.setdefault("TEST_TIMEOUT", "300")
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    with tempfile.TemporaryDirectory(dir=build) as repo:
        key = os.path.join(repo, "key")
        prkg = [sys.executable, os.path.join(REPO, "tools", "prkg.py")]
        public = subprocess.run(prkg + ["keygen", key], check=True, capture_output=True, text=True).stdout.strip()
        subprocess.run([sys.executable, os.path.join(REPO, "tools", "mkprkgs.py"), "--key", key, "--from",
                        os.environ.get("FROM") or build,
                        "-o", repo, "meson"], check=True)
        files = {"usr/bin/prkg": tool()}
        os.remove(key)
        for name in os.listdir(repo):
            with open(os.path.join(repo, name), "rb") as f:
                files["root/packages/" + name] = f.read()
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(
            http.server.SimpleHTTPRequestHandler, directory=repo))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        files["root/web.conf"] = "repo http://10.0.2.2:%d %s\n" % (server.server_port, public)  # QEMU's name of the host
        script = SCRIPT.replace("@SITE@", os.environ.get("SITE", ""))
        text, missing = run(sys.argv, "ninja", script, files, "prkg: the end")
        server.shutdown()
    if missing or "prkg: all is well" not in text:
        sys.exit("\nFAIL: prkg on PrismOS")
    print("\nprkg works on PrismOS")


if __name__ == "__main__":
    main()
