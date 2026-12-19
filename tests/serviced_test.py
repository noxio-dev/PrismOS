#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
Host-side test-suite of serviced, the PrismOS service manager (no QEMU).

    python3 tests/serviced_test.py [-v] [name-filter]

The daemon and service are built for the host (the same sources the PrismOS
package builds, against the host libc) and run as an ordinary supervisor over
a throw-away unit directory: every test writes its unit files, starts a fresh
serviced and drives it through service exactly like a user would.
"""
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import textwrap
import time
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = os.path.join(ROOT, "usr", "pkg", "serviced", "src")
CTL_SRC = os.path.join(ROOT, "usr", "pkg", "service", "src", "main.c")
BUILD = tempfile.mkdtemp(prefix="serviced-build-")
PRISMD = os.path.join(BUILD, "serviced")
PRISMCTL = os.path.join(BUILD, "service")


def build():
    cc = os.environ.get("HOSTCC", "gcc")
    san = ["-fsanitize=address,undefined", "-fno-omit-frame-pointer"]
    srcs = sorted(os.path.join(SRC, f) for f in os.listdir(SRC) if f.endswith(".c"))
    for out, files in ((PRISMD, srcs), (PRISMCTL, [CTL_SRC])):
        cmd = [cc, "-std=gnu11", "-Wall", "-Wextra", "-O1", "-g"] + san + ["-o", out] + files
        r = subprocess.run(cmd, capture_output=True, text=True)
        if r.returncode:
            sys.exit("build failed:\n" + r.stderr)
        if r.stderr.strip():
            print(r.stderr)


class Env:
    """One serviced instance over its own directories."""

    def __init__(self):
        self.dir = tempfile.mkdtemp(prefix="serviced-t-")
        self.units = os.path.join(self.dir, "units")
        self.vendor = os.path.join(self.dir, "vendor")
        self.run = os.path.join(self.dir, "run")
        os.makedirs(self.units)
        os.makedirs(self.vendor)
        self.proc = None
        self.sock = os.path.join(self.run, "control")
        self.conf = None

    def unit(self, name, text, vendor=False):
        d = self.vendor if vendor else self.units
        p = os.path.join(d, name)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write(textwrap.dedent(text).lstrip("\n"))
        return p

    def base(self):
        self.unit("basic.target", "[Unit]\nDescription=Basic\n")
        self.unit("multi-user.target", "[Unit]\nDescription=Multi-user\nAfter=basic.target\n")
        os.symlink("multi-user.target", os.path.join(self.units, "default.target"))

    def start(self, extra=()):
        args = [PRISMD, "--unit-dir=" + self.units, "--unit-dir=" + self.vendor,
                "--runtime-dir=" + self.run, "--conf=" + (self.conf or "/nonexistent")] + list(extra)
        self.log = open(os.path.join(self.dir, "serviced.log"), "w")
        e = dict(os.environ, ASAN_OPTIONS="detect_leaks=0")
        self.proc = subprocess.Popen(args, stdout=self.log, stderr=subprocess.STDOUT, env=e)
        for _ in range(100):
            if os.path.exists(self.sock):
                try:
                    if self.ctl("ping")[1] == "pong\n":
                        return
                except Exception:
                    pass
            time.sleep(0.05)
        raise RuntimeError("serviced did not come up:\n" + self.daemon_log())

    def ctl(self, *args, timeout=20):
        env = dict(os.environ, SERVICED_SOCKET=self.sock)
        r = subprocess.run([PRISMCTL, "--no-color"] + list(args), capture_output=True, text=True, env=env, timeout=timeout)
        return r.returncode, r.stdout + r.stderr

    def out(self, *args):
        return self.ctl(*args)[1]

    def show(self, unit, prop):
        out = self.out("show", unit, "-p", prop)
        for line in out.splitlines():
            if line.startswith(prop + "="):
                return line.split("=", 1)[1]
        return None

    def state(self, unit):
        return self.show(unit, "ActiveState")

    def sub(self, unit):
        return self.show(unit, "SubState")

    def wait_for(self, fn, what="condition", timeout=10.0):
        end = time.time() + timeout
        while time.time() < end:
            v = fn()
            if v:
                return v
            time.sleep(0.05)
        raise AssertionError("timeout waiting for " + what + "\n" + self.daemon_log())

    def wait_state(self, unit, state, timeout=10.0):
        return self.wait_for(lambda: self.state(unit) == state, "%s to be %s (is %s)" % (unit, state, self.state(unit)), timeout)

    def daemon_log(self):
        try:
            self.log.flush()
            return open(os.path.join(self.dir, "serviced.log")).read()
        except Exception:
            return ""

    def pid_alive(self, pid):
        try:
            os.kill(int(pid), 0)
        except (ProcessLookupError, ValueError):
            return False
        try:  # a zombie counts as gone
            with open("/proc/%d/stat" % int(pid)) as f:
                return f.read().split(")")[-1].split()[0] != "Z"
        except FileNotFoundError:
            return False

    def stop(self):
        if self.proc and self.proc.poll() is None:
            try:
                self.ctl("exit", timeout=30)
            except Exception:
                pass
            try:
                self.proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        if self.proc:
            self.exit_code = self.proc.returncode
        shutil.rmtree(self.dir, ignore_errors=True)


class T(unittest.TestCase):
    def setUp(self):
        self.e = Env()
        self.e.base()

    def tearDown(self):
        # a sanitizer finding in serviced turns into a test failure here
        log = self.e.daemon_log()
        self.e.stop()
        self.assertNotIn("ERROR: AddressSanitizer", log)
        self.assertNotIn("runtime error:", log)
        self.assertEqual(getattr(self.e, "exit_code", 0), 0, log)

    # ------------------------------------------------------------------ boot
    def test_boot_order_and_wants(self):
        e = self.e
        marker = os.path.join(e.dir, "order")
        for n, after in (("a", ""), ("b", "After=a.service"), ("c", "After=b.service")):
            e.unit(n + ".service", """
                [Unit]
                Description=svc %s
                %s
                [Service]
                Type=oneshot
                RemainAfterExit=yes
                ExecStart=/bin/sh -c 'echo %s >> %s; sleep 0.2'
                """ % (n, after, n, marker))
        e.unit("multi-user.target", """
            [Unit]
            Description=Multi-user
            After=basic.target
            Wants=c.service b.service a.service missing.service
            """)
        e.start()
        e.wait_state("multi-user.target", "active")
        self.assertEqual(open(marker).read().split(), ["a", "b", "c"])
        self.assertEqual(e.out("is-active", "c"), "active\n")

    def test_requires_failure_blocks_dependent(self):
        e = self.e
        e.unit("bad.service", "[Service]\nType=oneshot\nExecStart=/bin/false\n")
        e.unit("needs.service", """
            [Unit]
            Requires=bad.service
            After=bad.service
            [Service]
            ExecStart=/bin/sleep 100
            """)
        e.unit("multi-user.target", "[Unit]\nWants=needs.service\nAfter=basic.target\n")
        e.start()
        e.wait_state("multi-user.target", "active")     # Wants=: boot survives
        e.wait_state("bad.service", "failed")
        self.assertEqual(e.state("needs.service"), "inactive")
        rc, out = e.ctl("start", "needs")
        self.assertEqual(rc, 1)
        self.assertIn("dependency job for needs.service failed", out)

    def test_requires_missing_unit_refused(self):
        e = self.e
        e.unit("x.service", "[Unit]\nRequires=nope.service\n[Service]\nExecStart=/bin/sleep 5\n")
        e.start()
        rc, out = e.ctl("start", "x")
        self.assertNotEqual(rc, 0)
        self.assertIn("nope.service not found", out)

    def test_ordering_cycle_is_refused(self):
        e = self.e
        e.unit("p.service", "[Unit]\nRequires=q.service\nAfter=q.service\n[Service]\nExecStart=/bin/sleep 5\n")
        e.unit("q.service", "[Unit]\nRequires=p.service\nAfter=p.service\n[Service]\nExecStart=/bin/sleep 5\n")
        e.start()
        rc, out = e.ctl("start", "p")
        self.assertNotEqual(rc, 0)
        self.assertIn("cyclic", out)

    def test_cycle_broken_through_wants(self):
        e = self.e
        e.unit("p.service", "[Unit]\nWants=q.service\nAfter=q.service\n[Service]\nExecStart=/bin/sleep 50\n")
        e.unit("q.service", "[Unit]\nWants=p.service\nAfter=p.service\n[Service]\nExecStart=/bin/sleep 50\n")
        e.start()
        rc, out = e.ctl("start", "p")
        self.assertEqual(rc, 0, out)
        self.assertEqual(e.state("p.service"), "active")

    # ------------------------------------------------------- start/stop/kill
    def test_start_stop_kills_whole_group(self):
        e = self.e
        pidf = os.path.join(e.dir, "child.pid")
        e.unit("grp.service", """
            [Service]
            ExecStart=/bin/sh -c 'sleep 300 & echo $! > %s; wait'
            """ % pidf)
        e.start()
        self.assertEqual(e.ctl("start", "grp")[0], 0)
        child = int(e.wait_for(lambda: open(pidf).read().strip() if os.path.exists(pidf) else None, "child pid"))
        self.assertTrue(e.pid_alive(child))
        self.assertEqual(e.ctl("stop", "grp")[0], 0)
        self.assertEqual(e.state("grp.service"), "inactive")
        e.wait_for(lambda: not e.pid_alive(child), "background child killed with the group")

    def test_stop_escalates_to_sigkill(self):
        e = self.e
        e.unit("stubborn.service", """
            [Service]
            ExecStart=/bin/sh -c 'trap "" TERM; while :; do sleep 0.1; done'
            TimeoutStopSec=1s
            """)
        e.start()
        e.ctl("start", "stubborn")
        t0 = time.time()
        self.assertEqual(e.ctl("stop", "stubborn")[0], 0)
        dt = time.time() - t0
        self.assertGreater(dt, 0.8)
        self.assertLess(dt, 6)
        self.assertEqual(e.state("stubborn.service"), "failed")
        self.assertEqual(e.show("stubborn.service", "Result"), "timeout")

    def test_restart_changes_pid(self):
        e = self.e
        e.unit("r.service", "[Service]\nExecStart=/bin/sleep 100\n")
        e.start()
        e.ctl("start", "r")
        p1 = e.show("r.service", "MainPID")
        self.assertEqual(e.ctl("restart", "r")[0], 0)
        p2 = e.show("r.service", "MainPID")
        self.assertNotEqual(p1, p2)
        self.assertNotEqual(p2, "0")
        self.assertEqual(e.state("r.service"), "active")
        self.assertEqual(e.ctl("try-restart", "nothing-here")[0], 5)

    def test_try_restart_skips_inactive(self):
        e = self.e
        e.unit("t.service", "[Service]\nExecStart=/bin/sleep 100\n")
        e.start()
        self.assertEqual(e.ctl("try-restart", "t")[0], 0)
        self.assertEqual(e.state("t.service"), "inactive")

    def test_kill_command(self):
        e = self.e
        e.unit("k.service", "[Service]\nExecStart=/bin/sleep 100\n")
        e.start()
        e.ctl("start", "k")
        self.assertEqual(e.ctl("kill", "k", "--signal=KILL")[0], 0)
        e.wait_state("k.service", "failed")
        self.assertEqual(e.show("k.service", "Result"), "signal")

    # ------------------------------------------------------------- restart
    def test_restart_on_failure_and_clean_exit_stays_down(self):
        e = self.e
        cnt = os.path.join(e.dir, "cnt")
        e.unit("flaky.service", """
            [Service]
            ExecStart=/bin/sh -c 'echo x >> %s; n=$(wc -l < %s); [ $$n -ge 3 ] && exit 0; exit 1'
            Restart=on-failure
            RestartSec=100ms
            """ % (cnt, cnt))
        e.start()
        e.ctl("start", "flaky")
        e.wait_state("flaky.service", "inactive")
        self.assertEqual(len(open(cnt).read().split()), 3)
        self.assertEqual(e.show("flaky.service", "Result"), "success")

    def test_start_limit(self):
        e = self.e
        e.unit("loop.service", """
            [Unit]
            StartLimitIntervalSec=30s
            StartLimitBurst=3
            [Service]
            ExecStart=/bin/false
            Restart=always
            RestartSec=50ms
            """)
        e.start()
        e.ctl("start", "loop")
        e.wait_state("loop.service", "failed", 10)
        self.assertEqual(e.show("loop.service", "Result"), "start-limit-hit")
        self.assertEqual(e.ctl("reset-failed", "loop")[0], 0)
        self.assertEqual(e.state("loop.service"), "inactive")

    def test_start_limit_disabled(self):
        e = self.e
        cnt = os.path.join(e.dir, "n")
        e.unit("many.service", """
            [Unit]
            StartLimitIntervalSec=0
            [Service]
            ExecStart=/bin/sh -c 'echo . >> %s'
            Restart=always
            RestartSec=20ms
            """ % cnt)
        e.start()
        e.ctl("start", "many")
        e.wait_for(lambda: os.path.exists(cnt) and len(open(cnt).read()) >= 12, "12 restarts, no limit")
        self.assertNotEqual(e.state("many.service"), "failed")

    def test_restart_prevent_exit_status(self):
        e = self.e
        e.unit("rp.service", """
            [Service]
            ExecStart=/bin/sh -c 'exit 7'
            Restart=on-failure
            RestartPreventExitStatus=7
            """)
        e.start()
        e.ctl("start", "rp")
        e.wait_state("rp.service", "failed")
        time.sleep(0.4)
        self.assertEqual(e.state("rp.service"), "failed")

    def test_success_exit_status(self):
        e = self.e
        e.unit("se.service", "[Service]\nExecStart=/bin/sh -c 'exit 42'\nSuccessExitStatus=42\n")
        e.start()
        e.ctl("start", "se")
        e.wait_state("se.service", "inactive")

    # ------------------------------------------------------------- types
    def test_oneshot_multiple_exec_and_failure(self):
        e = self.e
        f = os.path.join(e.dir, "f")
        e.unit("o.service", """
            [Service]
            Type=oneshot
            ExecStart=/bin/sh -c 'echo 1 >> %s'
            ExecStart=/bin/sh -c 'echo 2 >> %s'
            """ % (f, f))
        e.unit("of.service", """
            [Service]
            Type=oneshot
            ExecStart=/bin/sh -c 'echo 1 >> %s'
            ExecStart=/bin/false
            ExecStart=/bin/sh -c 'echo never >> %s'
            """ % (f + "2", f + "2"))
        e.start()
        self.assertEqual(e.ctl("start", "o")[0], 0)
        self.assertEqual(open(f).read().split(), ["1", "2"])
        self.assertEqual(e.state("o.service"), "inactive")
        self.assertEqual(e.ctl("start", "of")[0], 1)
        self.assertEqual(open(f + "2").read().split(), ["1"])
        self.assertEqual(e.state("of.service"), "failed")

    def test_exec_prefixes_and_pre_post(self):
        e = self.e
        f = os.path.join(e.dir, "seq")
        e.unit("seq.service", """
            [Service]
            ExecStartPre=-/bin/false
            ExecStartPre=/bin/sh -c 'echo pre >> %s'
            ExecStart=/bin/sh -c 'echo main >> %s; exec sleep 100'
            ExecStartPost=/bin/sh -c 'echo post >> %s'
            ExecStop=/bin/sh -c 'echo stop >> %s'
            ExecStopPost=/bin/sh -c 'echo stoppost >> %s'
            """ % ((f,) * 5))
        e.start()
        self.assertEqual(e.ctl("start", "seq")[0], 0)
        e.wait_for(lambda: open(f).read().split()[-1] == "post", "post")
        e.ctl("stop", "seq")
        self.assertEqual(open(f).read().split(), ["pre", "main", "post", "stop", "stoppost"])

    def test_start_pre_failure_prevents_start(self):
        e = self.e
        f = os.path.join(e.dir, "ran")
        e.unit("pf.service", """
            [Service]
            ExecStartPre=/bin/false
            ExecStart=/bin/sh -c 'touch %s'
            """ % f)
        e.start()
        self.assertEqual(e.ctl("start", "pf")[0], 1)
        self.assertEqual(e.state("pf.service"), "failed")
        self.assertFalse(os.path.exists(f))

    def test_missing_executable(self):
        e = self.e
        e.unit("nx.service", "[Service]\nExecStart=/nonexistent/binary\n")
        e.start()
        rc, out = e.ctl("start", "nx")
        self.assertEqual(rc, 1)
        self.assertEqual(e.state("nx.service"), "failed")
        self.assertEqual(e.show("nx.service", "Result"), "exec")

    def test_forking_with_pidfile(self):
        e = self.e
        pidf = os.path.join(e.dir, "d.pid")
        e.unit("daemon.service", """
            [Service]
            Type=forking
            PIDFile=%s
            ExecStart=/bin/sh -c '(setsid sleep 300 & echo $! > %s) ; exit 0'
            """ % (pidf, pidf))
        e.start()
        self.assertEqual(e.ctl("start", "daemon")[0], 0)
        pid = open(pidf).read().strip()
        self.assertEqual(e.show("daemon.service", "MainPID"), pid)
        self.assertEqual(e.state("daemon.service"), "active")
        self.assertEqual(e.ctl("stop", "daemon")[0], 0)
        e.wait_for(lambda: not e.pid_alive(pid), "daemon killed through its pidfile")

    def test_forking_without_pidfile_tracks_group(self):
        e = self.e
        e.unit("fg.service", """
            [Service]
            Type=forking
            ExecStart=/bin/sh -c 'sleep 300 &'
            """)
        e.start()
        self.assertEqual(e.ctl("start", "fg")[0], 0)
        time.sleep(0.5)
        self.assertEqual(e.state("fg.service"), "active")
        e.ctl("stop", "fg")
        self.assertEqual(e.state("fg.service"), "inactive")

    def test_timeout_start_forking_never_returns(self):
        e = self.e
        e.unit("slow.service", """
            [Service]
            Type=forking
            ExecStart=/bin/sleep 100
            TimeoutStartSec=1s
            """)
        e.start()
        rc, out = e.ctl("start", "slow")
        self.assertEqual(rc, 1)
        self.assertEqual(e.show("slow.service", "Result"), "timeout")

    def test_remain_after_exit(self):
        e = self.e
        f = os.path.join(e.dir, "r")
        e.unit("rae.service", """
            [Service]
            Type=oneshot
            RemainAfterExit=yes
            ExecStart=/bin/true
            ExecStop=/bin/sh -c 'echo stopped > %s'
            """ % f)
        e.start()
        e.ctl("start", "rae")
        self.assertEqual(e.state("rae.service"), "active")
        self.assertEqual(e.sub("rae.service"), "exited")
        e.ctl("stop", "rae")
        self.assertEqual(open(f).read().strip(), "stopped")

    # --------------------------------------------------------- environment
    def test_environment_and_substitution(self):
        e = self.e
        out = os.path.join(e.dir, "env")
        envf = os.path.join(e.dir, "e.env")
        open(envf, "w").write('FROM_FILE="file value"\n# comment\nOTHER=2\n')
        e.unit("env.service", """
            [Service]
            Type=oneshot
            Environment=A=1 "B=two words"
            EnvironmentFile=%s
            EnvironmentFile=-/nonexistent
            WorkingDirectory=%s
            UMask=0027
            ExecStart=/bin/sh -c 'echo "$A|$B|$FROM_FILE|$OTHER|$$1|$$PWD|$SERVICED_UNIT" > %s; umask >> %s' x ${A}-${OTHER}
            """ % (envf, e.dir, out, out))
        e.start()
        self.assertEqual(e.ctl("start", "env")[0], 0)
        lines = open(out).read().splitlines()
        self.assertEqual(lines[0], "1|two words|file value|2|1-2|%s|env.service" % e.dir)
        self.assertEqual(lines[1], "0027")

    def test_specifiers_and_template(self):
        e = self.e
        out = os.path.join(e.dir, "tmpl")
        e.unit("echo@.service", """
            [Unit]
            Description=Echo %%i
            [Service]
            Type=oneshot
            ExecStart=/bin/sh -c 'echo "%%i|%%n|%%p" >> %s'
            """ % out)
        e.start()
        self.assertEqual(e.ctl("start", "echo@hello.service")[0], 0)
        self.assertEqual(e.ctl("start", "echo@world")[0], 0)
        self.assertEqual(sorted(open(out).read().split()), ["hello|echo@hello.service|echo", "world|echo@world.service|echo"])
        self.assertEqual(e.show("echo@hello.service", "Description"), "Echo hello")

    def test_dropin_overrides(self):
        e = self.e
        out = os.path.join(e.dir, "d")
        e.unit("di.service", "[Service]\nType=oneshot\nEnvironment=V=base\nExecStart=/bin/sh -c 'echo $V > %s'\n" % out)
        e.unit("di.service.d/10-over.conf", "[Service]\nEnvironment=V=dropin\n")
        e.start()
        e.ctl("start", "di")
        self.assertEqual(open(out).read().strip(), "dropin")
        self.assertIn("10-over.conf", e.out("cat", "di"))

    def test_stdout_to_file_and_null(self):
        e = self.e
        f = os.path.join(e.dir, "o.txt")
        e.unit("so.service", "[Service]\nType=oneshot\nStandardOutput=file:%s\nExecStart=/bin/echo to file\n" % f)
        e.unit("sn.service", "[Service]\nType=oneshot\nStandardOutput=null\nExecStart=/bin/echo gone\n")
        e.start()
        e.ctl("start", "so")
        e.ctl("start", "sn")
        self.assertEqual(open(f).read(), "to file\n")
        self.assertNotIn("gone", e.out("journal", "-u", "sn"))

    @unittest.skipUnless(os.geteuid() == 0, "needs root")
    def test_user_switch(self):
        e = self.e
        out = os.path.join(e.dir, "uid")
        e.unit("u.service", "[Service]\nType=oneshot\nUser=nobody\nExecStart=/usr/bin/id -u\nStandardOutput=file:%s\n" % out)
        e.start()
        os.chmod(e.dir, 0o777)
        rc, text = e.ctl("start", "u")
        self.assertEqual(rc, 0, text)
        self.assertNotEqual(open(out).read().strip(), "0")

    def test_runtime_directory(self):
        e = self.e
        e.unit("rd.service", "[Service]\nType=oneshot\nRuntimeDirectory=myrt\nExecStart=/bin/true\n")
        e.start()
        e.ctl("start", "rd")
        self.assertTrue(os.path.isdir(os.path.join(e.run, "myrt")))

    # --------------------------------------------------------------- reload
    def test_reload(self):
        e = self.e
        f = os.path.join(e.dir, "rl")
        e.unit("rl.service", """
            [Service]
            ExecStart=/bin/sleep 100
            ExecReload=/bin/sh -c 'echo reloaded:$MAINPID >> %s'
            """ % f)
        e.unit("norl.service", "[Service]\nExecStart=/bin/sleep 100\n")
        e.start()
        e.ctl("start", "rl")
        e.ctl("start", "norl")
        self.assertEqual(e.ctl("reload", "rl")[0], 0)
        self.assertEqual(open(f).read().strip(), "reloaded:" + e.show("rl.service", "MainPID"))
        self.assertEqual(e.state("rl.service"), "active")
        self.assertEqual(e.ctl("reload", "norl")[0], 1)
        # reload-or-restart: a reload for one, a restart for the other
        pid = e.show("norl.service", "MainPID")
        self.assertEqual(e.ctl("reload-or-restart", "norl")[0], 0)
        self.assertNotEqual(pid, e.show("norl.service", "MainPID"))

    # --------------------------------------------------------- dependencies
    def test_conflicts_stop_the_other(self):
        e = self.e
        e.unit("one.service", "[Unit]\nConflicts=two.service\n[Service]\nExecStart=/bin/sleep 100\n")
        e.unit("two.service", "[Service]\nExecStart=/bin/sleep 100\n")
        e.start()
        e.ctl("start", "two")
        self.assertEqual(e.state("two.service"), "active")
        e.ctl("start", "one")
        self.assertEqual(e.state("one.service"), "active")
        self.assertEqual(e.state("two.service"), "inactive")

    def test_stop_propagates_through_requires(self):
        e = self.e
        e.unit("base.service", "[Service]\nExecStart=/bin/sleep 100\n")
        e.unit("top.service", "[Unit]\nRequires=base.service\nAfter=base.service\n[Service]\nExecStart=/bin/sleep 100\n")
        e.start()
        e.ctl("start", "top")
        self.assertEqual(e.state("base.service"), "active")
        e.ctl("stop", "base")
        self.assertEqual(e.state("top.service"), "inactive")
        self.assertEqual(e.state("base.service"), "inactive")

    def test_restart_propagates_to_dependents_and_partof(self):
        e = self.e
        e.unit("base.service", "[Service]\nExecStart=/bin/sleep 100\n")
        e.unit("top.service", "[Unit]\nRequires=base.service\nAfter=base.service\n[Service]\nExecStart=/bin/sleep 100\n")
        e.unit("part.service", "[Unit]\nPartOf=base.service\n[Service]\nExecStart=/bin/sleep 100\n")
        e.start()
        e.ctl("start", "top")
        e.ctl("start", "part")
        before = {u: e.show(u + ".service", "MainPID") for u in ("base", "top", "part")}
        self.assertEqual(e.ctl("restart", "base")[0], 0)
        e.wait_for(lambda: e.state("top.service") == "active" and e.state("part.service") != "activating", "restart settled")
        after = {u: e.show(u + ".service", "MainPID") for u in ("base", "top", "part")}
        self.assertNotEqual(before["base"], after["base"])
        self.assertNotEqual(before["top"], after["top"])
        self.assertNotEqual(before["part"], after["part"])

    def test_binds_to_follows_the_bound_unit(self):
        e = self.e
        e.unit("host.service", "[Service]\nExecStart=/bin/sleep 100\n")
        e.unit("guest.service", "[Unit]\nBindsTo=host.service\nAfter=host.service\n[Service]\nExecStart=/bin/sleep 100\n")
        e.start()
        e.ctl("start", "guest")
        self.assertEqual(e.state("guest.service"), "active")
        e.ctl("kill", "host", "--signal=KILL")
        e.wait_state("guest.service", "inactive")

    def test_on_failure(self):
        e = self.e
        f = os.path.join(e.dir, "handler")
        e.unit("handler.service", "[Service]\nType=oneshot\nExecStart=/bin/sh -c 'echo ran > %s'\n" % f)
        e.unit("boom.service", "[Unit]\nOnFailure=handler.service\n[Service]\nExecStart=/bin/false\n")
        e.start()
        e.ctl("start", "boom", "--no-block")
        e.wait_for(lambda: os.path.exists(f), "OnFailure= handler")

    def test_requisite(self):
        e = self.e
        e.unit("req.service", "[Unit]\nRequisite=nothere.service\n[Service]\nExecStart=/bin/sleep 5\n")
        e.unit("nothere.service", "[Service]\nExecStart=/bin/sleep 5\n")
        e.start()
        rc, out = e.ctl("start", "req")
        self.assertEqual(rc, 1)
        self.assertIn("not active", out)
        e.ctl("start", "nothere")
        self.assertEqual(e.ctl("start", "req")[0], 0)

    def test_isolate(self):
        e = self.e
        e.unit("a.service", "[Service]\nExecStart=/bin/sleep 100\n")
        e.unit("b.service", "[Service]\nExecStart=/bin/sleep 100\n")
        e.unit("rescue.target", "[Unit]\nDescription=Rescue\nWants=b.service\nAllowIsolate=yes\nAfter=basic.target\n")
        e.unit("multi-user.target", "[Unit]\nWants=a.service\nAfter=basic.target\nAllowIsolate=yes\n")
        e.start()
        e.wait_state("a.service", "active")
        self.assertEqual(e.ctl("isolate", "rescue.target")[0], 0)
        self.assertEqual(e.state("a.service"), "inactive")
        self.assertEqual(e.state("b.service"), "active")
        self.assertEqual(e.state("multi-user.target"), "inactive")
        rc, out = e.ctl("isolate", "a.service")
        self.assertNotEqual(rc, 0)

    def test_conditions(self):
        e = self.e
        f = os.path.join(e.dir, "ran")
        e.unit("cond.service", "[Unit]\nConditionPathExists=/nonexistent/path\n[Service]\nType=oneshot\nExecStart=/bin/sh -c 'touch %s'\n" % f)
        e.unit("assert.service", "[Unit]\nAssertPathExists=/nonexistent/path\n[Service]\nExecStart=/bin/true\n")
        e.unit("condneg.service", "[Unit]\nConditionPathExists=!/nonexistent/path\n[Service]\nType=oneshot\nExecStart=/bin/sh -c 'touch %s'\n" % f)
        e.start()
        self.assertEqual(e.ctl("start", "cond")[0], 0)
        self.assertFalse(os.path.exists(f))
        self.assertEqual(e.state("cond.service"), "inactive")
        self.assertEqual(e.ctl("start", "assert")[0], 1)
        self.assertEqual(e.ctl("start", "condneg")[0], 0)
        self.assertTrue(os.path.exists(f))

    # ---------------------------------------------------------- unit files
    def test_enable_disable_mask(self):
        e = self.e
        e.unit("inst.service", "[Unit]\nDescription=Installable\n[Service]\nExecStart=/bin/sleep 100\n[Install]\nWantedBy=multi-user.target\n", vendor=True)
        e.start()
        self.assertEqual(e.out("is-enabled", "inst").strip(), "disabled")
        rc, out = e.ctl("enable", "inst")
        self.assertEqual(rc, 0, out)
        link = os.path.join(e.units, "multi-user.target.wants", "inst.service")
        self.assertTrue(os.path.islink(link))
        self.assertEqual(e.out("is-enabled", "inst").strip(), "enabled")
        # the wants link is honoured after a daemon-reload: a boot would start it
        self.assertIn("inst.service", e.show("multi-user.target", "Wants"))
        self.assertEqual(e.ctl("disable", "inst")[0], 0)
        self.assertFalse(os.path.lexists(link))
        self.assertEqual(e.out("is-enabled", "inst").strip(), "disabled")
        self.assertEqual(e.ctl("mask", "inst")[0], 0)
        self.assertEqual(e.out("is-enabled", "inst").strip(), "masked")
        rc, out = e.ctl("start", "inst")
        self.assertNotEqual(rc, 0)
        self.assertIn("masked", out)
        e.ctl("unmask", "inst")
        self.assertEqual(e.ctl("start", "inst")[0], 0)

    def test_enable_now_and_boot_with_enabled_unit(self):
        e = self.e
        e.unit("svc.service", "[Service]\nExecStart=/bin/sleep 100\n[Install]\nWantedBy=multi-user.target\n", vendor=True)
        e.start()
        e.ctl("enable", "svc", "--now")
        e.wait_state("svc.service", "active")
        e.ctl("exit")
        e.proc.wait(timeout=15)
        # a fresh daemon over the same directories starts the enabled unit by itself
        e.start()
        e.wait_state("svc.service", "active")
        self.assertEqual(e.out("is-enabled", "svc").strip(), "enabled")

    def test_enable_without_install_section_fails(self):
        e = self.e
        e.unit("noinst.service", "[Service]\nExecStart=/bin/true\n")
        e.start()
        rc, out = e.ctl("enable", "noinst")
        self.assertNotEqual(rc, 0)
        self.assertIn("no [Install]", out)

    def test_alias_and_default_target(self):
        e = self.e
        e.unit("real.service", "[Service]\nExecStart=/bin/sleep 100\n")
        os.symlink("real.service", os.path.join(e.units, "nick.service"))
        e.unit("other.target", "[Unit]\nDescription=Other\nAfter=basic.target\n")
        e.start()
        self.assertEqual(e.ctl("start", "nick")[0], 0)
        self.assertEqual(e.state("real.service"), "active")
        self.assertEqual(e.out("get-default").strip(), "multi-user.target")
        self.assertEqual(e.ctl("set-default", "other.target")[0], 0)
        self.assertEqual(e.out("get-default").strip(), "other.target")

    def test_pointer_file_default_target(self):
        # An older rootfs shipped default.target as a plain text file holding
        # just the name of the real target, not an INI unit nor a symlink.
        # serviced must treat it as an alias, not choke on it ("missing '='").
        e = self.e
        e.unit("other.target", "[Unit]\nDescription=Other\nAfter=basic.target\n")
        p = os.path.join(e.units, "default.target")
        if os.path.lexists(p):
            os.unlink(p)
        with open(p, "w") as f:
            f.write("other.target\n")
        e.start()
        self.assertEqual(e.out("get-default").strip(), "other.target")

    def test_daemon_reload_picks_up_changes(self):
        e = self.e
        e.unit("cfg.service", "[Unit]\nDescription=old\n[Service]\nExecStart=/bin/sleep 100\n")
        e.start()
        e.ctl("start", "cfg")
        pid = e.show("cfg.service", "MainPID")
        e.unit("cfg.service", "[Unit]\nDescription=new\n[Service]\nExecStart=/bin/sleep 200\n")
        self.assertEqual(e.show("cfg.service", "Description"), "old")
        self.assertEqual(e.ctl("daemon-reload")[0], 0)
        self.assertEqual(e.show("cfg.service", "Description"), "new")
        self.assertEqual(e.show("cfg.service", "MainPID"), pid)      # still running
        self.assertEqual(e.state("cfg.service"), "active")
        e.ctl("restart", "cfg")
        self.assertIn("sleep 200", e.show("cfg.service", "ExecStart"))

    def test_check_lints_unit_files(self):
        e = self.e
        good = e.unit("good.service", "[Service]\nExecStart=/bin/true\n")
        bad = e.unit("bad.service", "[Service]\nExecStart=relative/path\nBogus=1\nRestart=sometimes\n")
        noexec = e.unit("noexec.service", "[Service]\nRestart=no\n")
        nl = dict(os.environ, ASAN_OPTIONS="detect_leaks=0")
        r = subprocess.run([PRISMD, "--check", good], capture_output=True, text=True, env=nl)
        self.assertEqual(r.returncode, 0, r.stderr)
        r = subprocess.run([PRISMD, "--check", bad, noexec], capture_output=True, text=True, env=nl)
        self.assertEqual(r.returncode, 1)
        self.assertIn("not absolute", r.stderr)
        self.assertIn("unknown key Bogus", r.stderr)
        self.assertIn("no ExecStart", r.stderr)

    # ------------------------------------------------------------ journal etc
    def test_journal_and_status(self):
        e = self.e
        e.unit("chatty.service", """
            [Service]
            Type=oneshot
            ExecStart=/bin/sh -c 'echo line one; echo line two >&2'
            SyslogIdentifier=chat
            """)
        e.start()
        e.ctl("start", "chatty")
        out = e.out("journal", "-u", "chatty")
        self.assertIn("chat[chatty.service]: line one", out)
        self.assertIn("line two", out)
        self.assertEqual(len(e.out("journal", "-u", "chatty", "-n", "1").splitlines()), 1)
        st = e.out("status", "chatty")
        self.assertIn("Loaded: loaded", st)
        self.assertIn("ExecStart=/bin/sh (code=exited, status=0/SUCCESS)", st)
        self.assertIn("line one", st)

    def test_journal_follow(self):
        e = self.e
        e.unit("tick.service", "[Service]\nExecStart=/bin/sh -c 'sleep 0.5; echo tick-one; sleep 0.3; echo tick-two; sleep 100'\n")
        e.start()
        env = dict(os.environ, SERVICED_SOCKET=e.sock)
        p = subprocess.Popen([PRISMCTL, "--no-color", "journal", "-f", "-u", "tick"], stdout=subprocess.PIPE, text=True, env=env)
        time.sleep(0.3)
        e.ctl("start", "tick")
        got = ""
        end = time.time() + 8
        import select
        while time.time() < end and "tick-two" not in got:
            r, _, _ = select.select([p.stdout], [], [], 0.5)
            if r:
                got += os.read(p.stdout.fileno(), 4096).decode()
        p.kill()
        p.wait()
        self.assertIn("tick-one", got)
        self.assertIn("tick-two", got)

    def test_list_commands(self):
        e = self.e
        e.unit("l.service", "[Unit]\nDescription=Listed\nWants=m.service\n[Service]\nExecStart=/bin/sleep 100\n")
        e.unit("m.service", "[Service]\nExecStart=/bin/sleep 100\n")
        e.start()
        e.ctl("start", "l")
        out = e.out("list-units")
        self.assertIn("l.service", out)
        self.assertNotIn("basic.target\n\n", "x")
        self.assertIn("Listed", out)
        self.assertIn("m.service", e.out("list-units", "-t", "service"))
        self.assertNotIn("multi-user.target", e.out("list-units", "-t", "service"))
        self.assertIn("l.service", e.out("list-unit-files"))
        deps = e.out("list-dependencies", "l.service", "--all")
        self.assertIn("m.service", deps)
        rev = e.out("list-dependencies", "m.service", "--reverse", "--all")
        self.assertIn("l.service", rev)
        self.assertEqual(e.ctl("is-active", "l")[0], 0)
        self.assertEqual(e.ctl("is-active", "m2")[0], 3)
        self.assertEqual(e.ctl("is-failed", "l")[0], 3)

    def test_status_exit_codes_and_not_found(self):
        e = self.e
        e.unit("up.service", "[Service]\nExecStart=/bin/sleep 100\n")
        e.start()
        self.assertEqual(e.ctl("status", "up")[0], 3)
        e.ctl("start", "up")
        self.assertEqual(e.ctl("status", "up")[0], 0)
        rc, out = e.ctl("status", "ghost")
        self.assertEqual(rc, 4)
        self.assertIn("not-found", out)
        self.assertIn("State:", e.out("status"))

    def test_analyze(self):
        e = self.e
        e.unit("slowish.service", "[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/bin/sleep 0.4\n")
        e.unit("multi-user.target", "[Unit]\nWants=slowish.service\nAfter=basic.target\n")
        e.start()
        e.wait_state("multi-user.target", "active")
        e.wait_for(lambda: "Startup finished" in e.out("analyze", "time"), "boot finished")
        self.assertIn("slowish.service", e.out("analyze", "blame"))
        self.assertIn("multi-user.target", e.out("analyze", "critical-chain"))

    def test_no_block_and_job_list(self):
        e = self.e
        e.unit("sl.service", "[Service]\nType=oneshot\nExecStart=/bin/sleep 1\n")
        e.start()
        t0 = time.time()
        self.assertEqual(e.ctl("start", "sl", "--no-block")[0], 0)
        self.assertLess(time.time() - t0, 0.8)
        self.assertIn("sl.service", e.out("list-jobs"))
        e.wait_for(lambda: "sl.service" not in e.out("list-jobs"), "job done")

    # -------------------------------------------------------------- shutdown
    def test_exit_stops_everything(self):
        e = self.e
        e.unit("long.service", "[Service]\nExecStart=/bin/sleep 300\nExecStop=/bin/sh -c 'echo bye > %s'\n" % os.path.join(e.dir, "bye"))
        e.unit("multi-user.target", "[Unit]\nWants=long.service\nAfter=basic.target\n")
        e.start()
        e.wait_state("long.service", "active")
        pid = e.show("long.service", "MainPID")
        e.ctl("exit")
        e.proc.wait(timeout=15)
        self.assertFalse(e.pid_alive(pid))
        self.assertEqual(open(os.path.join(e.dir, "bye")).read().strip(), "bye")

    def test_sigterm_shuts_down(self):
        e = self.e
        e.unit("sl.service", "[Service]\nExecStart=/bin/sleep 300\n")
        e.unit("multi-user.target", "[Unit]\nWants=sl.service\nAfter=basic.target\n")
        e.start()
        e.wait_state("sl.service", "active")
        pid = e.show("sl.service", "MainPID")
        e.proc.send_signal(signal.SIGTERM)
        e.proc.wait(timeout=15)
        self.assertFalse(e.pid_alive(pid))

    def test_sighup_reloads(self):
        e = self.e
        e.unit("h.service", "[Unit]\nDescription=v1\n[Service]\nExecStart=/bin/sleep 5\n")
        e.start()
        e.unit("h.service", "[Unit]\nDescription=v2\n[Service]\nExecStart=/bin/sleep 5\n")
        e.proc.send_signal(signal.SIGHUP)
        e.wait_for(lambda: e.show("h.service", "Description") == "v2", "SIGHUP reload")

    def test_config_file(self):
        e = self.e
        e.conf = os.path.join(e.dir, "serviced.conf")
        open(e.conf, "w").write("[Manager]\nDefaultRestartSec=1s\nDefaultTimeoutStopSec=3s\nDefaultEnvironment=GLOBAL=yes\n")
        e.unit("c.service", "[Service]\nType=oneshot\nExecStart=/bin/sh -c 'echo $GLOBAL > %s'\n" % os.path.join(e.dir, "g"))
        e.start()
        self.assertEqual(e.show("c.service", "TimeoutStopUSec"), "3000000")
        self.assertEqual(e.show("c.service", "RestartUSec"), "1000000")
        e.ctl("start", "c")
        self.assertEqual(open(os.path.join(e.dir, "g")).read().strip(), "yes")

    def test_many_services_fd_budget(self):
        e = self.e
        names = []
        for i in range(24):
            n = "s%02d" % i
            names.append(n + ".service")
            e.unit(n + ".service", "[Service]\nExecStart=/bin/sh -c 'echo %s; exec sleep 100'\n" % n)
        e.unit("multi-user.target", "[Unit]\nWants=%s\nAfter=basic.target\n" % " ".join(names))
        e.start()
        e.wait_state("multi-user.target", "active")
        for n in names:
            e.wait_state(n, "active")
        self.assertEqual(sum(1 for line in e.out("list-units", "-t", "service").splitlines() if " running " in line), 24)
        fds = len(os.listdir("/proc/%d/fd" % e.proc.pid))
        self.assertLess(fds, 64, "serviced must fit PrismOS' 64-descriptor budget with 24 services (%d used)" % fds)

    # --------------------------------------------------- the units we ship
    SHIPPED = os.path.join(ROOT, "usr", "rootfs", "usr", "lib", "serviced", "system")

    def test_shipped_units_lint_clean(self):
        files = sorted(os.path.join(self.SHIPPED, f) for f in os.listdir(self.SHIPPED)
                       if f.endswith((".service", ".target")) and not os.path.islink(os.path.join(self.SHIPPED, f)))
        self.assertGreater(len(files), 8)
        nl = dict(os.environ, ASAN_OPTIONS="detect_leaks=0")
        r = subprocess.run([PRISMD, "--check"] + files, capture_output=True, text=True, env=nl)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn("unknown key", r.stderr)

    def test_shipped_boot_graph(self):
        e = self.e
        shutil.rmtree(e.units)
        os.makedirs(e.units)
        shutil.copytree(self.SHIPPED, e.vendor, symlinks=True, dirs_exist_ok=True)
        e.start(["--no-start"])
        self.assertEqual(e.state("default.target"), "inactive")      # --no-start: nothing ran
        deps = e.out("list-dependencies", "default.target", "--all")
        for want in ("multi-user.target", "basic.target", "sysinit.target", "getty.target",
                     "getty@tty0.service", "getty@ttyS0.service", "rc-hostname.service",
                     "rc-keymap.service", "rc-compat.service"):
            self.assertIn(want, deps, want)
        self.assertNotIn("keyboard-setup.service", deps)          # opt-in
        self.assertEqual(e.out("get-default").strip(), "multi-user.target")
        self.assertEqual(e.out("is-enabled", "getty@tty0").strip(), "enabled-vendor")
        self.assertEqual(e.out("is-enabled", "keyboard-setup").strip(), "disabled")
        self.assertEqual(e.show("getty@tty0.service", "Description"), "Login on tty0")
        after = e.show("getty@ttyS0.service", "After")
        self.assertIn("rc-compat.service", after)
        self.assertIn("basic.target", after)
        # the console login is meant to come back for ever
        self.assertEqual(e.show("getty@tty0.service", "Restart"), "always")
        self.assertEqual(e.show("getty@tty0.service", "StartLimitIntervalUSec"), "0")
        self.assertEqual(e.show("rescue.target", "Wants"), "rescue.service")
        # enabling a new terminal links it into getty.target in the writable dir
        self.assertEqual(e.ctl("enable", "getty@tty1")[0], 0)
        self.assertTrue(os.path.islink(os.path.join(e.units, "getty.target.wants", "getty@tty1.service")))
        self.assertEqual(e.out("is-enabled", "getty@tty1").strip(), "enabled")
        self.assertIn("getty@tty1.service", e.out("list-dependencies", "getty.target"))

    def test_shipped_rc_compat_skips_handled_scripts(self):
        d = os.path.join(self.e.dir, "rc.d")
        os.makedirs(d)
        for n in ("S00mounts", "S05hostname", "S10keymap", "S20extra", "S30other"):
            with open(os.path.join(d, n), "w") as f:
                f.write("#!/bin/sh\necho ran-%s\n" % n)
            os.chmod(os.path.join(d, n), 0o755)
        open(os.path.join(d, "README"), "w").write("not a script")
        script = open(os.path.join(ROOT, "usr", "rootfs", "usr", "lib", "serviced", "rc-compat")).read().replace("/etc/rc.d", d)
        p = os.path.join(self.e.dir, "rc-compat")
        open(p, "w").write(script)
        os.chmod(p, 0o755)
        r = subprocess.run([p], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0)
        self.assertIn("ran-S20extra", r.stdout)
        self.assertIn("ran-S30other", r.stdout)
        for skipped in ("S00mounts", "S05hostname", "S10keymap"):
            self.assertNotIn("ran-" + skipped, r.stdout)

    def test_access_control_and_bad_requests(self):
        e = self.e
        e.start()
        # a word the daemon does not know: with the FreeBSD grammar the
        # client would take a lone one as a unit (status), so send it in
        # the command-first order where it stays a command
        rc, out = e.ctl("frobnicate", "x")
        self.assertEqual(rc, 2)
        self.assertIn("Unknown command", out)
        rc, out = e.ctl("list-units", "--bogus")
        self.assertEqual(rc, 2)
        self.assertEqual(e.ctl("start")[0], 1)


if __name__ == "__main__":
    verbose = "-v" in sys.argv
    args = [a for a in sys.argv[1:] if a != "-v"]
    build()
    loader = unittest.TestLoader()
    suite = loader.loadTestsFromTestCase(T)
    if args:
        suite = unittest.TestSuite(t for t in suite if any(a in t.id() for a in args))
    res = unittest.TextTestRunner(verbosity=2 if verbose else 1).run(suite)
    shutil.rmtree(BUILD, ignore_errors=True)
    sys.exit(0 if res.wasSuccessful() else 1)
