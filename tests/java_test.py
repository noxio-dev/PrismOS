#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
OpenJDK 17 on PrismOS (after usr/ports/openjdk/build.sh), under QEMU, on the
kernel of build/kernel and the packages of build/prkgs-root (make prkgimage): javac
compiles a program there, which checks the language, both compilers of the JVM,
threads, the collectors, files, processes, the network and a window.

    tests/java_test.py [qemu]      JDK=build/selfbase/openjdk/openjdk-out: the one PrismOS built

With REPO=build/prkgs, prkg takes the newer packages and the JDK from a web
server with that directory, and the machine starts again before Java runs.
"""
import functools
import http.server
import os
import re
import sys
import tempfile
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from packaged import BUILD, run                      # noqa: E402

# The words that the test waits for are made while it runs, never typed.
SCRIPT = """#!/bin/sh
cd /root; export DISPLAY=:0
java -Xint -version; echo "interpreter: exit $?"
java -version; echo "version: exit $?"
time javac Check.java; echo "javac: exit $?"
time java -Xmx512m Check; echo "check: exit $?"
java -Xmx256m -XX:+UseSerialGC Check gc; echo "serial: exit $?"
java -Xmx256m -XX:+UseParallelGC Check gc; echo "parallel: exit $?"
java -Xmx256m -XX:+UseShenandoahGC Check gc; echo "shenandoah: exit $?"
java -Xmx3g -Xms64m Check gc; echo "big heap: exit $?"
sleep 5; time java Check window; echo "window: exit $?"
ls hs_err* 2>/dev/null && head -60 hs_err*
grep -E 'MemFree|OomKills' /proc/meminfo
echo "java: the end"
"""
INSTALL = """#!/bin/sh
if [ ! -f /root/installed ]; then
    sed -i 's|^repo [^ ]*|repo http://10.0.2.2:@PORT@|' /etc/prkg.conf
    sleep 3; uname -v; prkg update && prkg upgrade && prkg install openjdk17 jdktools && prkg check openjdk17 jdktools kernel
    echo "install: exit $?"; touch /root/installed; sync; reboot; sleep 60
fi
uname -v; ls /boot; prkg list | grep -E 'jdk|kernel'; file /usr/bin/java | cut -c1-60
"""
WANT = ["interpreter", "version", "javac", "check", "serial", "parallel", "shenandoah", "big heap", "window"]


def main():
    with open(os.path.join(HERE, "Check.java")) as f:
        files = {"root/Check.java": f.read()}
    script, trees, want, reboots = SCRIPT, [os.environ.get("JDK") or os.path.join(BUILD, "openjdk", "out")], WANT, 0
    if os.environ.get("REPO"):
        class Quiet(http.server.SimpleHTTPRequestHandler):
            def log_message(self, *args):
                pass
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(
            Quiet, directory=os.path.abspath(os.environ["REPO"])))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        script = INSTALL.replace("@PORT@", str(server.server_port)) + SCRIPT.split("\n", 1)[1]
        trees, want, reboots = [], ["install", *WANT], 1
    with tempfile.TemporaryDirectory(dir=BUILD, prefix="java-test.") as tmp:
        text, missing = run(tmp, trees, script, files, "java: the end", *sys.argv[1:2],
                            timeout=int(os.environ.get("TEST_TIMEOUT", "300")), reboots=reboots)
    done = dict(re.findall(r"^\W*([a-z ]+): exit (\d+)", text, re.M))
    print()
    for name in want:
        print("%-12s %s" % (name, {"0": "ok", None: "not reached"}.get(done.get(name), "FAIL, exit %s" % done.get(name))))
    if missing or any(done.get(n) != "0" for n in want):
        sys.exit("\nFAIL: Java on PrismOS")
    print("\nJava works on PrismOS")


if __name__ == "__main__":
    main()
