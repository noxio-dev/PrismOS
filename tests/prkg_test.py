#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""prkg on the host, in throw-away roots (make prkgtest, seconds, no root)."""
import functools
import http.server
import importlib.util
import io
import json
import os
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PRKG = os.path.join(REPO, "tools", "prkg.py")
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("prkg", PRKG)
prkg = importlib.util.module_from_spec(spec)
spec.loader.exec_module(prkg)


class Test(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.top = t.name
        self.root = self.top + "/root"
        self.repo = self.top + "/repo"
        os.makedirs(self.root + "/usr/bin")
        os.makedirs(self.root + "/etc")
        os.makedirs(self.repo)
        os.symlink("usr/bin", self.root + "/bin")

    def run_prkg(self, *args, ok=True):
        r = subprocess.run([sys.executable, PRKG, "--root", self.root, *args], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0 if ok else 1, r.stdout + r.stderr)
        self.assertNotIn("Traceback", r.stderr)
        return r.stdout + r.stderr

    def make(self, name, version, files, depends="", out=None):
        tree = tempfile.mkdtemp(dir=self.top)
        for path, data in files.items():
            os.makedirs(os.path.dirname(os.path.join(tree, path)), exist_ok=True)
            if data.startswith("->"):
                os.symlink(data[2:], os.path.join(tree, path))
            else:
                self.write(os.path.join(tree, path), data)
                os.chmod(os.path.join(tree, path), 0o755 if "bin/" in path else 0o644)
        return self.run_prkg("build", tree, "--name", name, "--version", version, "--depends", depends,
                             "-o", out or self.repo).strip()

    def write(self, path, data):
        with open(path, "w") as f:
            f.write(data)

    def read(self, rel):
        with open(os.path.join(self.root, rel)) as f:
            return f.read()

    def has(self, rel):
        return os.path.lexists(os.path.join(self.root, rel))

    def tree(self):
        return sorted(os.path.join(d, n) for d, ds, fs in os.walk(self.root) for n in ds + fs
                      if "prkg" not in d + n and "/var" not in d + "/" + n)

    def test_versions(self):
        order = ["1.0rc1", "1.0", "1.0-2", "1.0p1", "1.0.1", "1.2-2", "1.2.1-1", "1.10", "14.2.0"]
        self.assertEqual(sorted(reversed(order), key=prkg.version_key), order)
        self.assertTrue(prkg.satisfies("14.2.0-1", "14.2.0"))

    def test_install_and_remove(self):
        before = self.tree()
        p = self.make("a", "1", {"usr/bin/a": "one", "usr/share/a/x": "x", "usr/bin/b": "->a"})
        self.assertIn("a 1 installed", self.run_prkg("install", p))
        self.assertEqual(self.read("usr/bin/b"), "one")
        self.assertTrue(os.access(self.root + "/usr/bin/a", os.X_OK))
        self.assertEqual(self.run_prkg("owner", self.root + "/bin/a").strip(), "a")
        self.run_prkg("check")
        self.write(self.root + "/usr/bin/a", "two")
        self.assertIn("/usr/bin/a: changed", self.run_prkg("check", ok=False))
        self.run_prkg("remove", "a")
        self.assertEqual(self.tree(), before)

    def test_upgrade_drops_old_files(self):
        self.run_prkg("install", self.make("a", "1", {"usr/bin/a": "1", "usr/bin/old": "1"}))
        self.run_prkg("install", self.make("a", "2", {"usr/bin/a": "2"}))
        self.assertEqual(self.read("usr/bin/a"), "2")
        self.assertFalse(self.has("usr/bin/old"))

    def test_same_tree_same_package(self):
        x = self.make("a", "1", {"usr/bin/a": "1"}, out=self.top + "/x")
        y = self.make("a", "1", {"usr/bin/a": "1"}, out=self.top + "/y")
        with open(x, "rb") as f, open(y, "rb") as g:
            self.assertEqual(f.read(), g.read())

    def test_conflicts(self):
        self.write(self.root + "/usr/bin/a", "image")
        p = self.make("a", "1", {"usr/bin/a": "new", "usr/lib/z": "z"})
        self.assertIn("--overwrite", self.run_prkg("install", p, ok=False))
        self.assertEqual(self.read("usr/bin/a"), "image")
        self.assertFalse(self.has("usr/lib"))
        self.run_prkg("install", "--overwrite", p)
        self.assertEqual(self.read("usr/bin/a"), "new")
        q = self.make("b", "1", {"usr/bin/a": "other"})
        self.assertIn("belongs to a", self.run_prkg("install", "--overwrite", q, ok=False))

    def test_settings_stay(self):
        self.run_prkg("install", self.make("a", "1", {"etc/a.conf": "1", "etc/b.conf": "1"}))
        self.write(self.root + "/etc/a.conf", "mine")
        self.run_prkg("install", self.make("a", "1.1", {"etc/a.conf": "1", "etc/b.conf": "1"}))
        self.assertFalse(self.has("etc/a.conf.prkg-dist"))
        self.run_prkg("install", self.make("a", "2", {"etc/a.conf": "2", "etc/b.conf": "2"}))
        self.assertEqual((self.read("etc/a.conf"), self.read("etc/a.conf.prkg-dist")), ("mine", "2"))
        self.assertEqual(self.read("etc/b.conf"), "2")
        self.run_prkg("remove", "a")
        self.assertEqual(sorted(os.listdir(self.root + "/etc")), ["a.conf"])

    def test_the_system(self):
        """What starts it is not removed; the loader's settings stay."""
        self.make("kernel", "1", {"boot/kernel/kernel": "1", "boot/loader.conf": "a"})
        self.run_prkg("install", self.repo + "/kernel-1-x86_64.prkg")
        self.assertIn("does not start", self.run_prkg("remove", "kernel", ok=False))
        self.write(self.root + "/boot/loader.conf", "mine")
        self.run_prkg("install", self.make("kernel", "2", {"boot/kernel/kernel": "2", "boot/loader.conf": "b"}))
        self.assertEqual((self.read("boot/kernel/kernel"), self.read("boot/loader.conf")), ("2", "mine"))
        self.assertEqual(self.read("boot/loader.conf.prkg-dist"), "b")
        self.assertFalse(self.has("boot/kernel.old"))       # not the system that runs
        self.run_prkg("check")

    def test_shared_directory(self):
        self.run_prkg("install", self.make("a", "1", {"usr/share/d/a": "a"}))
        self.run_prkg("install", self.make("b", "1", {"usr/share/d/b": "b"}))
        self.run_prkg("remove", "a")
        self.assertTrue(self.has("usr/share/d/b"))
        self.run_prkg("remove", "b")
        self.assertFalse(self.has("usr/share"))

    def forge(self, files, members):
        """A package whose manifest and content are what we say."""
        m = {"format": 1, "name": "evil", "version": "1", "arch": "any", "description": "", "depends": [],
             "files": files}
        raw = io.BytesIO()
        with tarfile.open(fileobj=raw, mode="w") as tar:
            for name, data in [(prkg.MANIFEST, json.dumps(m).encode()), *members]:
                t = tarfile.TarInfo(name)
                t.size = len(data)
                tar.addfile(t, io.BytesIO(data))
        path = self.top + "/evil.prkg"
        with open(path, "wb") as f:
            f.write(subprocess.run(["gzip", "-c"], input=raw.getvalue(), capture_output=True, check=True).stdout)
        return path

    def test_bad_packages_change_nothing(self):
        def file(path, data=b"x", sha=None):
            return {"path": path, "type": "file", "mode": 0o644, "size": len(data),
                    "sha256": sha or prkg.hashlib.sha256(data).hexdigest()}
        def folder(path):
            return {"path": path, "type": "dir", "mode": 0o755}
        usr = [folder("usr"), folder("usr/bin")]
        link = {"path": "usr/l", "type": "link", "target": self.top}
        os.symlink(self.top, self.root + "/usr/out")
        before = self.tree()
        for files, members in (
                ([file("../x")], [("../x", b"x")]),
                ([file("/x")], [("/x", b"x")]),
                ([file("bin/x")], [("bin/x", b"x")]),
                (usr + [file("usr/out/x")], [("usr/out/x", b"x")]),
                (usr + [folder("usr/out"), file("usr/out/x")], [("usr/out/x", b"x")]),
                (usr + [link, file("usr/l/x")], [("usr/l/x", b"x")]),
                ([file("var/lib/prkg/installed/z.json")], [("var/lib/prkg/installed/z.json", b"x")]),
                (usr + [file("usr/bin/x", sha="0" * 64)], [("usr/bin/x", b"x")]),
                ([file("usr/n/x")], [("usr/n/x", b"x")]),
                (usr + [folder("usr/n"), file("usr/n/x"), file("usr/n/y")], [("usr/n/x", b"x")]),
                (usr + [file("usr/bin/x")], [("usr/bin/x", b"x"), ("usr/bin/y", b"y")]),
                (usr + [{"path": "usr/bin/x", "type": "device"}], []),
                (usr + [{"path": "usr/bin/x"}], [])):
            with self.subTest(files=files):
                self.run_prkg("install", self.forge(files, members), ok=False)
                self.assertEqual(self.tree(), before)
        self.assertFalse(os.path.exists(self.top + "/x"))
        p = self.make("a", "1", {"usr/bin/a": "one" * 9999})
        with open(p, "r+b") as f:
            f.truncate(os.path.getsize(p) // 2)
        self.run_prkg("install", p, ok=False)
        self.write(self.top + "/no.prkg", "text")
        self.run_prkg("install", self.top + "/no.prkg", ok=False)
        self.assertEqual(self.tree(), before)

    def test_stopped_install_ends_later(self):
        p = self.make("a", "1", {"usr/bin/a": "one", "usr/bin/b": "two"})
        self.write(self.root + "/usr/bin/a", "one")             # renamed before the stop
        self.write(self.root + "/usr/bin/b.prkg-new", "tw")     # not yet
        self.run_prkg("install", p)
        self.run_prkg("check")
        self.assertFalse(self.has("usr/bin/b.prkg-new"))

    def test_dependencies(self):
        a = self.make("a", "1", {"usr/bin/a": "a"}, depends="b>=2")
        self.assertIn("no such package", self.run_prkg("install", a, ok=False))
        old = self.make("b", "1", {"usr/bin/b": "b"})
        self.assertIn("needs b>=2", self.run_prkg("install", a, old, ok=False))
        new = self.make("b", "2", {"usr/bin/b": "b"}, depends="a")      # a circle
        out = self.run_prkg("install", a, new)
        self.assertLess(out.index("b 2"), out.index("a 1"))
        self.assertIn("a needs b", self.run_prkg("remove", "b", ok=False))
        self.assertIn("a needs b>=2", self.run_prkg("install", old, ok=False))
        self.run_prkg("remove", "a", "b")

    def conf(self, line):
        self.write(self.root + "/etc/prkg.conf", line + "\n")

    def test_directory_of_packages(self):
        self.make("tool", "1", {"usr/bin/tool": "1"}, depends="libx>=1")
        self.make("libx", "1", {"usr/lib/libx.so": "1"})
        self.run_prkg("index", self.repo)
        for bad in "repo packages", "tool", "repo ftp://example.org " + "0" * 64, "repo https://example.org key":
            self.conf(bad)
            self.assertIn("repo /directory", self.run_prkg("update", ok=False))
        self.conf("repo https://example.org")
        self.assertIn("needs its public key", self.run_prkg("update", ok=False))
        self.conf("repo " + self.repo)
        self.assertIn("prkg update", self.run_prkg("install", "tool", ok=False))
        self.assertIn("2 packages", self.run_prkg("update"))
        self.run_prkg("install", "tool")
        self.assertEqual(self.read("usr/lib/libx.so"), "1")
        self.assertIn("nothing to upgrade", self.run_prkg("upgrade"))
        self.make("tool", "1.1", {"usr/bin/tool": "2"}, depends="libx>=1")
        self.run_prkg("index", self.repo)
        self.run_prkg("update")
        self.assertIn("[installed: 1]", self.run_prkg("search", "tool"))
        self.run_prkg("upgrade")
        self.assertEqual(self.read("usr/bin/tool"), "2")

    def test_file_of_the_repository_changed(self):
        p = self.make("a", "1", {"usr/bin/a": "a"})
        self.run_prkg("index", self.repo)
        self.conf("repo " + self.repo)
        self.run_prkg("update")
        with open(p, "ab") as f:
            f.write(b"!")
        self.assertIn("wrong checksum", self.run_prkg("install", "a", ok=False))
        self.assertFalse(self.has("usr/bin/a"))

    def test_ed25519(self):
        def v(key, message, sig):
            return prkg.verify(bytes.fromhex(key), message, bytes.fromhex(sig))
        # RFC 8032, 7.1: tests 1 and 3
        good = [("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a", b"",
                 "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46b"
                 "d25bf5f0595bbe24655141438e7a100b"),
                ("fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025", b"\xaf\x82",
                 "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc659"
                 "4a7c15e9716ed28dc027beceea1ec40a")]
        for key, message, sig in good:
            self.assertTrue(v(key, message, sig))
            self.assertFalse(v(key, message + b"x", sig))
            for i in 0, 31, 32, 63:             # one bit of R, of s
                b = bytearray.fromhex(sig)
                b[i] ^= 1
                self.assertFalse(v(key, message, b.hex()))
            more = int.from_bytes(bytes.fromhex(sig)[32:], "little") + prkg.L    # the same s, written otherwise
            self.assertFalse(v(key, message, sig[:64] + more.to_bytes(32, "little").hex()))
        self.assertFalse(v(good[1][0], good[0][1], good[0][2]))

    def test_web(self):
        handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=self.repo)
        http.server.SimpleHTTPRequestHandler.log_message = lambda *a: None
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        secret = self.top + "/key"
        key = self.run_prkg("keygen", secret).strip()
        self.assertEqual(os.stat(secret).st_mode & 0o777, 0o600)
        self.run_prkg("keygen", secret, ok=False)       # never over another
        self.conf("repo http://127.0.0.1:%d/ %s" % (server.server_port, key))
        self.assertIn("404", self.run_prkg("update", ok=False))
        p = self.make("a", "1~rc1+x", {"usr/bin/a": "a"})
        self.run_prkg("index", self.repo)
        self.assertIn("index.sig", self.run_prkg("update", ok=False))           # no signature
        self.assertIn(key, self.run_prkg("index", self.repo, "--key", secret))
        self.assertIn("signature verified", self.run_prkg("update"))
        self.run_prkg("install", "a")
        self.assertEqual(self.read("usr/bin/a"), "a")
        self.run_prkg("remove", "a")
        index, sig = self.repo + "/index.json", self.repo + "/index.sig"
        first = []
        for path in index, sig:
            with open(path) as f:
                first.append(f.read())
        # the server sends another package, longer, or of the same size
        with open(p, "rb") as f:
            data = f.read()
        for bad in data + b"!", data[:-1] + b"!":
            with open(p, "wb") as f:
                f.write(bad)
            self.run_prkg("install", "a", ok=False)
            self.assertFalse(self.has("usr/bin/a"))
        # and a list that describes it
        self.write(index, first[0].replace("rc1", "rc2"))
        self.assertIn("WRONG SIGNATURE", self.run_prkg("update", ok=False))
        other = self.top + "/other"
        self.run_prkg("keygen", other)
        self.run_prkg("index", self.repo, "--key", other)
        self.assertIn("WRONG SIGNATURE", self.run_prkg("update", ok=False))
        # an old list, with its good signature
        with open(p, "wb") as f:
            f.write(data)
        time.sleep(1.1)
        self.run_prkg("index", self.repo, "--key", secret)
        self.run_prkg("update")
        self.write(index, first[0])
        self.write(sig, first[1])
        self.assertIn("older", self.run_prkg("update", ok=False))
        self.run_prkg("install", "a")                   # the last good list still serves
        # a directory may be signed too
        self.conf("repo %s %s" % (self.repo, key))
        self.run_prkg("update")
        self.write(index, first[0] + " ")
        self.assertIn("WRONG SIGNATURE", self.run_prkg("update", ok=False))

    def test_mkprkgs(self):
        for p in "selfbase/meson/meson-out/usr/bin/ninja", "selfbase/binutils/binutils-out/ld":
            os.makedirs(os.path.dirname(self.top + "/" + p))
            self.write(self.top + "/" + p, "x")
        os.mkdir(self.top + "/selfbase/binutils/binutils-out/selfhost")
        r = subprocess.run([sys.executable, REPO + "/tools/mkprkgs.py", "--from", self.top + "/selfbase",
                            "-o", self.repo], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.conf("repo " + self.repo)
        self.run_prkg("update")
        self.run_prkg("install", "meson", "binutils")
        self.assertTrue(self.has("usr/bin/ninja") and self.has("usr/bin/ld") and not self.has("usr/bin/selfhost"))


if __name__ == "__main__":
    unittest.main()
