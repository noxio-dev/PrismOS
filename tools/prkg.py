#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
prkg -- installs .prkg packages on PrismOS (/usr/bin/prkg; docs/PRKG.md).

  prkg update                  read the lists of the repositories (/etc/prkg.conf)
  prkg search [word]           what they have
  prkg install <name|file>...  install packages, with what they need
  prkg upgrade [name]...       install the newer versions
  prkg remove <name>...        remove packages
  prkg list                    what is installed
  prkg info <name|file>        one package
  prkg files <name|file>       its files
  prkg owner <path>            the package a file came from
  prkg check [name]...         compare the installed files with their checksums

  prkg build <tree> --name N --version V [--description D] [--depends "a b>=2"]
             [--arch A] [-o dir]        make a package of a directory
  prkg index <dir> [--key F]   make index.json, the list of the packages of a directory,
                               and sign it with the secret key F
  prkg keygen <file>           make a secret key (with openssl), print its public key

  --root <dir>   work on the system in <dir>
  --overwrite    install: replace files that belong to no package

A repository is a directory, or a web address, whose list must be signed.
Python's standard library only; PrismOS's Python has neither zlib nor ssl: gzip
and curl do that work.
"""
import argparse
import contextlib
import fcntl
import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.parse

ARCH = "x86_64"
MANIFEST = ".PRKG/manifest.json"
NAME = re.compile(r"[a-z0-9][a-z0-9+._-]*")
VERSION = re.compile(r"[0-9][A-Za-z0-9.+_~-]*")
DEPENDS = re.compile(r"([a-z0-9][a-z0-9+._-]*)(?:>=([0-9][A-Za-z0-9.+_~-]*))?")
# links to /usr/... in the image: a file has one name only
MERGED = ("bin", "sbin", "lib", "lib64")
NEW = ".prkg-new"
KERNEL, OLD = "boot/kernel/kernel", "boot/kernel.old"
# without these nothing starts
ESSENTIAL = ("base", "kernel", "libc", "loader")
MOST = 16 << 20                         # bytes of a list


class Error(Exception):
    pass


def settings(rel):
    """Files that the user may have changed: an upgrade leaves them."""
    return rel.startswith(("etc/", "root/", "home/")) or rel == "boot/loader.conf"


def match(pattern, text, what):
    if not isinstance(text, str) or not pattern.fullmatch(text):
        raise Error("%r is not %s" % (text, what))
    return text


# ---- versions --------------------------------------------------------------
def version_key(text):
    """1.0rc1 < 1.0 < 1.0p1 < 1.0.1; what follows the last `-` is the release."""
    def part(s):
        key = []
        for t in re.findall(r"[0-9]+|[A-Za-z]+", s):
            if t.isdigit():
                key.append((3, int(t), ""))
            else:
                key.append((0 if t.lower() in ("alpha", "beta", "pre", "rc", "dev") else 2, 0, t))
        return key + [(1, 0, "")]
    version, _, release = text.rpartition("-")
    return (part(version), part(release)) if version else (part(release), part("0"))


def satisfies(version, least):
    return not least or version_key(version) >= version_key(least)


# ---- signatures ------------------------------------------------------------
# Ed25519 (RFC 8032), only to verify: nothing here is secret.  openssl signs.
P = 2 ** 255 - 19
L = 2 ** 252 + 27742317777372353535851937790883648493
D = -121665 * pow(121666, -1, P) % P
SIGNED = b"prkg index 1\n"              # the key signs nothing else by mistake


def point(data):
    """The point (X, Y, Z, T) that 32 bytes name."""
    y = int.from_bytes(data, "little")
    sign, y = y >> 255, y & (1 << 255) - 1
    if y >= P:
        raise ValueError
    x2 = (y * y - 1) * pow(D * y * y + 1, -1, P) % P
    x = pow(x2, (P + 3) // 8, P)
    if (x * x - x2) % P:
        x = x * pow(2, (P - 1) // 4, P) % P
    if (x * x - x2) % P or not x and sign:
        raise ValueError
    if x & 1 != sign:
        x = P - x
    return x, y, 1, x * y % P


def add(p, q):
    a, b = (p[1] - p[0]) * (q[1] - q[0]) % P, (p[1] + p[0]) * (q[1] + q[0]) % P
    c, d = 2 * p[3] * q[3] * D % P, 2 * p[2] * q[2] % P
    e, f, g, h = b - a, d - c, d + c, b + a
    return e * f % P, g * h % P, f * g % P, e * h % P


def times(n, p):
    q = (0, 1, 1, 0)
    while n:
        if n & 1:
            q = add(q, p)
        p, n = add(p, p), n >> 1
    return q


def verify(key, message, signature):
    """Did the owner of the public key sign this message?"""
    if len(key) != 32 or len(signature) != 64:
        return False
    s = int.from_bytes(signature[32:], "little")
    if s >= L:
        return False
    try:
        a, r = point(key), point(signature[:32])
    except ValueError:
        return False
    h = int.from_bytes(hashlib.sha512(signature[:32] + key + message).digest(), "little") % L
    base = point((4 * pow(5, -1, P) % P).to_bytes(32, "little"))
    x, y = times(s, base), add(r, times(h, a))
    return (x[0] * y[2] - y[0] * x[2]) % P == 0 and (x[1] * y[2] - y[1] * x[2]) % P == 0


def openssl(*args):
    try:
        r = subprocess.run(["openssl", *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    except FileNotFoundError:
        raise Error("openssl is not installed")
    if r.returncode:
        raise Error("openssl: %s" % (r.stderr.decode(errors="replace").strip().splitlines() or ["failed"])[-1])
    return r.stdout


def public_key(path):
    der = openssl("pkey", "-in", path, "-pubout", "-outform", "DER")
    if len(der) != 44 or der[:12] != bytes.fromhex("302a300506032b6570032100"):
        raise Error("%s is not an Ed25519 key" % path)
    return der[12:]


def cmd_keygen(o):
    secret = openssl("genpkey", "-algorithm", "ed25519")
    with open(os.open(o.file, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "wb") as f:
        f.write(secret)
    print(public_key(o.file).hex())


# ---- the package file ------------------------------------------------------
def check_path(path):
    parts = path.split("/") if isinstance(path, str) else [""]
    if any(p in ("", ".", "..") for p in parts) or "\0" in path or "\n" in path:
        raise Error("bad path in the package: %r" % (path,))
    if parts[0] in MERGED:
        raise Error("%s: /%s is a link in PrismOS, use usr/" % (path, parts[0]))
    if parts[0] == ".PRKG" or path.startswith("var/lib/prkg") or path.endswith(NEW):
        raise Error("%s: this name is prkg's own" % path)
    return path


def check_manifest(m):
    try:
        if m["format"] != 1:
            raise Error("package format %r: this prkg is too old" % m["format"])
        match(NAME, m["name"], "a package name")
        match(VERSION, m["version"], "a version")
        for d in m["depends"]:
            match(DEPENDS, d, "a dependency")
        seen = set()
        for f in m["files"]:
            check_path(f["path"])
            if f["path"] in seen:
                raise Error("%s is twice in the package" % f["path"])
            seen.add(f["path"])
            if f["type"] == "file":
                match(re.compile("[0-9a-f]{64}"), f["sha256"], "a SHA-256")
                if type(f["size"]) is not int or f["size"] < 0:
                    raise Error("%s: bad size" % f["path"])
            elif f["type"] == "link":
                if not isinstance(f["target"], str) or not f["target"] or "\0" in f["target"]:
                    raise Error("%s: bad link" % f["path"])
            elif f["type"] != "dir":
                raise Error("%s: unknown type %r" % (f["path"], f["type"]))
            if f["type"] != "link" and (type(f["mode"]) is not int or not 0 <= f["mode"] <= 0o7777):
                raise Error("%s: bad mode" % f["path"])
        dirs = {f["path"] for f in m["files"] if f["type"] == "dir"} | {""}
        for path in seen:
            if path.rpartition("/")[0] not in dirs:
                raise Error("%s: its directory is not in the package" % path)
        if not isinstance(m["arch"], str) or not isinstance(m["description"], str):
            raise Error("bad manifest")
    except (KeyError, TypeError, AttributeError) as e:
        raise Error("bad manifest: %r" % e)
    return m


@contextlib.contextmanager
def opened(path):
    """The tar stream of a package and its manifest."""
    if not os.path.isfile(path):
        raise Error("%s: no such file" % path)
    try:
        with open(path, "rb") as f:
            p = subprocess.Popen(["gzip", "-dc"], stdin=f, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    except FileNotFoundError:
        raise Error("gzip is not installed")
    try:
        try:
            with tarfile.open(fileobj=p.stdout, mode="r|") as tar:
                first = tar.next()
                if first is None or first.name != MANIFEST or not first.isreg() or first.size > 64 << 20:
                    raise Error("%s is not a .prkg" % path)
                yield tar, check_manifest(json.loads(tar.extractfile(first).read().decode()))
        except (tarfile.TarError, ValueError, EOFError) as e:
            raise Error("%s: damaged package (%s)" % (path, e))
    finally:
        p.stdout.close()
        p.wait()


def read_manifest(path):
    with opened(path) as (_, m):
        return m


def hash_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while block := f.read(1 << 18):
            h.update(block)
    return h.hexdigest()


def cmd_build(o):
    tree = o.tree
    if not os.path.isdir(tree):
        raise Error("%s: no such directory" % tree)
    files = []
    for top, dirs, names in os.walk(tree):
        dirs.sort()
        for n in sorted(dirs + names):
            full = os.path.join(top, n)
            st = os.lstat(full)
            f = {"path": os.path.relpath(full, tree)}
            if stat.S_ISLNK(st.st_mode):
                f.update(type="link", target=os.readlink(full))
            elif stat.S_ISDIR(st.st_mode):
                f.update(type="dir", mode=stat.S_IMODE(st.st_mode))
            elif stat.S_ISREG(st.st_mode):
                f.update(type="file", mode=stat.S_IMODE(st.st_mode), size=st.st_size, sha256=hash_file(full))
            else:
                raise Error("%s: neither a file, a directory nor a link" % full)
            files.append(f)
    files.sort(key=lambda f: f["path"])
    if not any(f["type"] != "dir" for f in files):
        raise Error("%s holds no file" % tree)
    m = check_manifest({"format": 1, "name": o.name, "version": o.version, "arch": o.arch,
                        "description": o.description, "depends": o.depends.split(), "files": files})
    os.makedirs(o.output, exist_ok=True)
    out = os.path.join(o.output, "%s-%s-%s.prkg" % (o.name, o.version, o.arch))
    with open(out + ".part", "wb") as f:
        p = subprocess.Popen(["gzip", "-c"], stdin=subprocess.PIPE, stdout=f)
        with tarfile.open(fileobj=p.stdin, mode="w|", format=tarfile.PAX_FORMAT) as tar:
            def add(name, size, data):
                t = tarfile.TarInfo(name)       # no date, no owner: the same tree
                t.size, t.mode = size, 0o644    # gives the same package
                tar.addfile(t, data)
            with tempfile.TemporaryFile() as j:
                j.write(json.dumps(m, sort_keys=True).encode())
                size = j.tell()
                j.seek(0)
                add(MANIFEST, size, j)
            for f in files:
                if f["type"] == "file":
                    with open(os.path.join(tree, f["path"]), "rb") as data:
                        add(f["path"], f["size"], data)
        p.stdin.close()
        if p.wait():
            raise Error("gzip failed")
    with open(out + ".part", "r+b") as f:       # nor gzip's date
        f.seek(4)
        f.write(bytes(4))
    os.replace(out + ".part", out)
    print(out)


# ---- the system ------------------------------------------------------------
class System:
    def __init__(self, root):
        self.root = os.path.realpath(root)
        if not os.path.isdir(self.root):
            raise Error("%s: no such directory" % root)
        self.state = os.path.join(self.root, "var/lib/prkg")
        self.db = os.path.join(self.state, "installed")
        self.lists = os.path.join(self.state, "repos")
        self.cache = os.path.join(self.root, "var/cache/prkg")
        self.installed = {}
        if os.path.isdir(self.db):
            for n in sorted(os.listdir(self.db)):
                if n.endswith(".json"):
                    with open(os.path.join(self.db, n), encoding="utf-8") as f:
                        self.installed[n[:-5]] = json.load(f)

    def path(self, rel):
        return os.path.join(self.root, rel)

    @contextlib.contextmanager
    def lock(self):
        try:
            os.makedirs(self.db, exist_ok=True)
            f = open(os.path.join(self.state, "lock"), "w")
        except PermissionError:
            raise Error("only root can change the system")
        with f:
            try:
                fcntl.lockf(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError:
                raise Error("another prkg is running")
            self.__init__(self.root)            # what it may just have changed
            yield

    def owners(self):
        return {f["path"]: n for n, m in self.installed.items() for f in m["files"] if f["type"] != "dir"}

    def save(self, m):
        write_json(os.path.join(self.db, m["name"] + ".json"), m)
        self.installed[m["name"]] = m

    def check_parents(self, rel):
        """Through a link, a file would land somewhere else."""
        p = self.root
        for part in rel.split("/")[:-1]:
            p = os.path.join(p, part)
            if not os.path.lexists(p):
                return
            if os.path.islink(p) or not os.path.isdir(p):
                raise Error("%s: %s is not a directory" % (rel, p))

    def same(self, f):
        """Is the file on the disk the one of this manifest entry?"""
        p = self.path(f["path"])
        if f["type"] == "link":
            return os.path.islink(p) and os.readlink(p) == f["target"]
        return (os.path.isfile(p) and not os.path.islink(p) and os.path.getsize(p) == f["size"]
                and hash_file(p) == f["sha256"])

    # Everything is written beside its place, checked, then renamed: a bad
    # package or a full disk changes nothing.  Stopped among the renames, the
    # same command again finds its own files and ends the work.
    def install(self, path, overwrite):
        with opened(path) as (tar, m):
            name, old = m["name"], self.installed.get(m["name"])
            if m["arch"] not in (ARCH, "any"):
                raise Error("%s is for %s" % (name, m["arch"]))
            before = {f["path"]: f for f in old["files"]} if old else {}
            owners, clash, keep, fresh = self.owners(), [], set(), []
            for f in m["files"]:
                rel, full = f["path"], self.path(f["path"])
                self.check_parents(rel)
                there = os.path.lexists(full)
                if f["type"] == "dir":
                    if there and (os.path.islink(full) or not os.path.isdir(full)):
                        raise Error("/%s exists and is not a directory" % rel)
                    if not there:
                        fresh.append(rel)
                    continue
                if there and os.path.isdir(full) and not os.path.islink(full):
                    raise Error("/%s exists and is a directory" % rel)
                owner = owners.get(rel, name)
                if owner != name:
                    raise Error("/%s belongs to %s" % (rel, owner))
                if not there or self.same(f):
                    continue
                if settings(rel):               # the user's stay
                    if rel not in before or before[rel]["type"] == "dir" or not self.same(before[rel]):
                        keep.add(rel)
                elif rel not in before and not overwrite:
                    clash.append(rel)
            if clash:
                raise Error("%s: these files exist and belong to no package (--overwrite replaces them):\n  /%s%s"
                            % (name, "\n  /".join(clash[:10]),
                               "\n  and %d more" % (len(clash) - 10) if len(clash) > 10 else ""))
            made, staged = [], []
            try:
                for rel in sorted(fresh):       # a directory comes before what it holds
                    os.mkdir(self.path(rel), 0o755)
                    made.append(rel)
                regular = [f for f in m["files"] if f["type"] == "file"]
                for f in regular:
                    t = tar.next()
                    if t is None or not t.isreg() or t.name != f["path"] or t.size != f["size"]:
                        raise Error("%s: the files are not those of the manifest" % path)
                    self.unpack(tar.extractfile(t), f, staged)
                if tar.next() is not None:
                    raise Error("%s: the files are not those of the manifest" % path)
                for f in m["files"]:
                    if f["type"] == "link":
                        self.stage(f, staged)
                        os.symlink(f["target"], self.path(f["path"]) + NEW)
            except BaseException:
                for rel in staged:
                    with contextlib.suppress(OSError):
                        os.unlink(self.path(rel) + NEW)
                for rel in reversed(made):
                    with contextlib.suppress(OSError):
                        os.rmdir(self.path(rel))
                raise
        entries = {f["path"]: f for f in m["files"]}
        kernel = KERNEL in entries and not self.same(entries[KERNEL])
        if kernel:
            self.keep_kernel()
        for rel in staged:
            if rel in keep and before.get(rel) == entries[rel]:     # only the user changed it
                os.unlink(self.path(rel) + NEW)
                continue
            os.replace(self.path(rel) + NEW, self.path(rel) + (".prkg-dist" if rel in keep else ""))
            if rel in keep:
                print("  /%s is yours and stays; the package's is /%s.prkg-dist" % (rel, rel))
        for f in m["files"]:
            if f["type"] == "dir" and f["path"] in made:
                self.owned(self.path(f["path"]))
                os.chmod(self.path(f["path"]), f["mode"])
        m["made"] = sorted(set(made) | set(old["made"] if old else ()))
        self.save(m)
        os.sync()
        if old:
            now = {f["path"] for f in m["files"]}
            self.delete([f for f in old["files"] if f["path"] not in now], name)
        if kernel and self.root == "/":
            print("  reboot to start the new kernel")
        print("%s %s %s" % (name, m["version"], "installed" if not old else "installed (was %s)" % old["version"]))

    def keep_kernel(self):
        """The kernel that runs, which is known to work, and its modules go to
        /boot/kernel.old: the boot menu offers it, and the loader takes it by
        itself when the new one does not load.  A kernel that never ran, or
        that failed, takes nobody's place."""
        full, old = self.path(KERNEL), self.path(OLD)
        if self.root != "/" or not os.path.exists(full):
            return
        u = os.uname()
        with open(full, "rb") as f:
            if u.version.encode() not in f.read():
                print("  the kernel in place is not the one that runs: %s" % (
                    "/%s stays" % OLD if os.path.exists(old + "/kernel") else "it is not kept"))
                return
        shutil.rmtree(old + NEW, ignore_errors=True)
        os.mkdir(old + NEW, 0o755)
        modules = self.path("usr/lib/modules/" + u.release)
        for path in [full] + [os.path.join(modules, n) for n in (os.listdir(modules) if os.path.isdir(modules) else ())
                              if n.endswith(".kmod")]:
            shutil.copyfile(path, os.path.join(old + NEW, os.path.basename(path)))
        os.sync()                               # whole on the disk before the new kernel is
        shutil.rmtree(old, ignore_errors=True)
        os.rename(old + NEW, old)
        print("  the kernel before this one stays in /%s (Previous kernel in the boot menu)" % OLD)

    def stage(self, f, staged):
        new = self.path(f["path"]) + NEW
        if os.path.lexists(new):                # of a prkg that was stopped
            os.unlink(new)
        staged.append(f["path"])
        return new

    def owned(self, path):
        if os.geteuid() == 0:
            os.chown(path, 0, 0)

    def unpack(self, data, f, staged):
        new, h = self.stage(f, staged), hashlib.sha256()
        fd = os.open(new, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "wb") as out:
            while block := data.read(1 << 18):
                h.update(block)
                out.write(block)
        if h.hexdigest() != f["sha256"]:
            raise Error("/%s: wrong checksum, the package is damaged" % f["path"])
        self.owned(new)
        os.chmod(new, f["mode"])                # after chown, which clears setuid

    def delete(self, files, name):
        """Files of a package that are no longer its own, then its empty directories."""
        others = {f["path"] for n, m in self.installed.items() if n != name for f in m["files"]}
        for f in files:
            full = self.path(f["path"])
            if f["type"] == "dir" or f["path"] in others or not os.path.lexists(full):
                continue
            self.check_parents(f["path"])
            if settings(f["path"]) and os.path.lexists(full + ".prkg-dist"):
                os.unlink(full + ".prkg-dist")
            if settings(f["path"]) and not self.same(f):
                print("  /%s was changed and stays" % f["path"])
            elif os.path.isdir(full) and not os.path.islink(full):
                print("  /%s is now a directory and stays" % f["path"])
            else:
                os.unlink(full)

    def remove(self, name):
        m = self.installed[name]
        self.delete(m["files"], name)
        for rel in sorted(m["made"], reverse=True):
            heirs = [o for n, o in self.installed.items() if n != name
                     and any(f["path"] == rel and f["type"] == "dir" for f in o["files"])]
            if heirs:                           # the last one to use it removes it
                if rel not in heirs[0]["made"]:
                    heirs[0]["made"].append(rel)
                    self.save(heirs[0])
                continue
            with contextlib.suppress(OSError):
                os.rmdir(self.path(rel))
        os.unlink(os.path.join(self.db, name + ".json"))
        del self.installed[name]
        os.sync()
        print("%s %s removed" % (name, m["version"]))

    # ---- repositories ------------------------------------------------------
    def repos(self):
        conf, out = self.path("etc/prkg.conf"), []
        if os.path.exists(conf):
            with open(conf, encoding="utf-8") as f:
                for n, line in enumerate(f, 1):
                    words = line.split("#")[0].split()
                    if not words:
                        continue
                    web = len(words) > 1 and words[1].startswith(("https://", "http://"))
                    if words[0] != "repo" or len(words) not in (2, 3) or not (web or words[1].startswith("/")) \
                            or len(words) == 3 and not re.fullmatch("[0-9a-f]{64}", words[2]):
                        raise Error("%s:%d: expected `repo /directory` or `repo https://address <public key>`" % (conf, n))
                    if web and len(words) != 3:
                        raise Error("%s:%d: a repository of the network needs its public key" % (conf, n))
                    out.append((words[1].rstrip("/"), words[2] if len(words) == 3 else ""))
        return out

    def list_file(self, repo):
        return os.path.join(self.lists, hashlib.sha256(" ".join(repo).encode()).hexdigest()[:16] + ".json")

    def available(self):
        """name: its newest version; the first repository wins a tie."""
        best = {}
        for repo in self.repos():
            repo_dir = repo[0]
            if not os.path.exists(self.list_file(repo)):
                raise Error("no list of %s yet: run `prkg update`" % repo_dir)
            with open(self.list_file(repo), encoding="utf-8") as f:
                for p in check_index(json.load(f), repo_dir)["packages"]:
                    if p["arch"] in (ARCH, "any") and (p["name"] not in best or version_key(p["version"])
                                                       > version_key(best[p["name"]]["version"])):
                        best[p["name"]] = dict(p, repo_dir=repo_dir)
        return best

    def fetch(self, p):
        os.makedirs(self.cache, exist_ok=True)
        to = os.path.join(self.cache, p["file"])
        if not (os.path.isfile(to) and hash_file(to) == p["sha256"]):
            copy(p["repo_dir"], p["file"], to + ".part", p["size"], show=True)
            if os.path.getsize(to + ".part") != p["size"] or hash_file(to + ".part") != p["sha256"]:
                os.unlink(to + ".part")
                raise Error("%s: wrong checksum, not the file of the list (try `prkg update`)" % p["file"])
            os.replace(to + ".part", to)
        return to


def write_json(path, data):
    os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
    with open(path + ".part", "w", encoding="utf-8") as f:
        json.dump(data, f, sort_keys=True, indent=1)
        f.flush()
        os.fsync(f.fileno())
    os.replace(path + ".part", path)


def copy(repo_dir, name, to, most, show=False):
    """A file of a repository, of `most` bytes at most."""
    path = repo_dir + "/" + name
    if repo_dir.startswith("/"):
        try:
            shutil.copyfile(path, to)
        except OSError as e:
            raise Error("%s: %s" % (path, e.strerror))
        return
    path = repo_dir + "/" + urllib.parse.quote(name)
    if show:
        print("%s (%.1f MiB)" % (path, most / (1 << 20)), flush=True)
    with contextlib.suppress(FileNotFoundError):
        os.unlink(to)
    try:                                        # -q: not the settings of the user's .curlrc
        r = subprocess.run(["curl", "-q", "-fsSL", "--proto", "=http,https", "--max-redirs", "5", "--retry", "2",
                            "--proto-redir", "=https" if path.startswith("https:") else "=http,https",
                            "--connect-timeout", "20", "--speed-limit", "100", "--speed-time", "60", "--globoff",
                            "--max-filesize", str(most), "-A", "prkg", "-o", to, "--url", path],
                           stdin=subprocess.DEVNULL, stderr=subprocess.PIPE)
    except FileNotFoundError:
        raise Error("curl is not installed")
    if r.returncode or not os.path.exists(to):  # (an empty file is not written)
        with contextlib.suppress(FileNotFoundError):
            os.unlink(to)
        why = r.stderr.decode(errors="replace").strip().splitlines()
        raise Error("%s: %s" % (path, why[-1] if why else "nothing came"))


def check_index(index, where):
    try:
        if index["format"] != 1:
            raise Error("%s: this prkg is too old" % where)
        for p in index["packages"]:
            match(NAME, p["name"], "a package name")
            match(VERSION, p["version"], "a version")
            match(re.compile(r"[A-Za-z0-9][A-Za-z0-9+._~-]*\.prkg"), p["file"], "a package file")
            match(re.compile("[0-9a-f]{64}"), p["sha256"], "a SHA-256")
            for d in p["depends"]:
                match(DEPENDS, d, "a dependency")
            if type(p["size"]) is not int or p["size"] < 0:
                raise Error("%s: bad size" % where)
            str(p["arch"]), str(p["description"])
        if type(index.get("date", 0)) is not int:
            raise Error("%s: bad date" % where)
    except (KeyError, TypeError, ValueError, AttributeError) as e:
        raise Error("%s: bad index (%r)" % (where, e))
    return index


def cmd_index(o):
    packages, seen = [], {}
    for n in sorted(os.listdir(o.dir)):
        if n.endswith(".prkg"):
            full = os.path.join(o.dir, n)
            m = read_manifest(full)
            key = (m["name"], m["version"], m["arch"])
            if key in seen:
                raise Error("%s and %s are the same package" % (seen[key], n))
            seen[key] = n
            packages.append({k: m[k] for k in ("name", "version", "arch", "description", "depends")}
                            | {"file": n, "size": os.path.getsize(full), "sha256": hash_file(full)})
    # the date: an old list, signed too, must not hide a newer one
    index = check_index({"format": 1, "packages": packages} | ({"date": int(time.time())} if o.key else {}), o.dir)
    path, sig = os.path.join(o.dir, "index.json"), os.path.join(o.dir, "index.sig")
    key = public_key(o.key) if o.key else None
    with contextlib.suppress(FileNotFoundError):
        os.unlink(sig)                          # of the list before
    write_json(path, index)
    if key:
        with open(path, "rb") as f:
            message = SIGNED + f.read()
        with tempfile.NamedTemporaryFile() as t:
            t.write(message)
            t.flush()
            signature = openssl("pkeyutl", "-sign", "-rawin", "-inkey", o.key, "-in", t.name)
        if not verify(key, message, signature):
            raise Error("openssl made a bad signature")
        with open(sig, "w") as f:
            f.write(signature.hex() + "\n")
    print("%s: %d packages%s" % (path, len(packages), ", signed by " + key.hex() if key else ""))


# ---- commands --------------------------------------------------------------
def cmd_update(o, s):
    if not s.repos():
        raise Error("no repository in %s" % s.path("etc/prkg.conf"))
    with s.lock():
        os.makedirs(s.lists, exist_ok=True)
        for repo in s.repos():
            (repo_dir, key), to = repo, s.list_file(repo)
            copy(repo_dir, "index.json", to + ".new", MOST)
            with open(to + ".new", "rb") as f:
                data = f.read()
            if key:
                copy(repo_dir, "index.sig", to + ".sig", 1000)
                with open(to + ".sig", "rb") as f:
                    signature = f.read().strip()
                os.unlink(to + ".sig")
                if not re.fullmatch(b"[0-9a-f]{128}", signature) \
                        or not verify(bytes.fromhex(key), SIGNED + data, bytes.fromhex(signature.decode())):
                    os.unlink(to + ".new")
                    raise Error("%s: WRONG SIGNATURE: this list is not from the owner of the key" % repo_dir)
            try:
                index = check_index(json.loads(data.decode()), repo_dir)
            except ValueError:
                raise Error("%s: index.json is not JSON" % repo_dir)
            if key and os.path.exists(to):
                with open(to, encoding="utf-8") as f:
                    if index.get("date", 0) < json.load(f).get("date", 0):
                        raise Error("%s: this list is older than the one of the last update" % repo_dir)
            os.replace(to + ".new", to)
            print("%s: %d packages%s" % (repo_dir, len(index["packages"]), ", signature verified" if key else ""))


def is_file(arg):
    return arg.endswith(".prkg") or "/" in arg


def plan(s, wanted, files):
    """What to install, dependencies first.  files: name -> (manifest, path)."""
    repo = None
    order, state = [], {}

    def need(name, least, asked, why):
        nonlocal repo
        if state.get(name) == "done" or state.get(name) == "open":      # a circle is fine
            have = files[name][0] if name in files else repo[name]
            if not satisfies(have["version"], least):
                raise Error("%s needs %s>=%s, there is %s" % (why, name, least, have["version"]))
            return
        old = s.installed.get(name)
        if name in files:
            p = files[name][0]
        else:
            if old and not asked and satisfies(old["version"], least):
                return
            if repo is None:
                repo = s.available()
            p = repo.get(name)
            if p is None:
                raise Error("%s: no such package%s" % (name, " (%s needs it)" % why if why else ""))
            if old and version_key(p["version"]) <= version_key(old["version"]) and satisfies(old["version"], least):
                print("%s %s is already installed" % (name, old["version"]))
                return
        if not satisfies(p["version"], least):
            raise Error("%s needs %s>=%s, there is %s" % (why, name, least, p["version"]))
        state[name] = "open"
        for d in p["depends"]:
            dep, least = DEPENDS.fullmatch(d).groups()
            need(dep, least, False, name)
        state[name] = "done"
        order.append(name)

    for name in wanted:
        need(name, None, True, None)
    # and what is installed must still find what it needs
    new = {n: (files[n][0] if n in files else repo[n]) for n in order}
    for n, m in {**s.installed, **new}.items():
        for d in m["depends"]:
            dep, least = DEPENDS.fullmatch(d).groups()
            if dep in new and not satisfies(new[dep]["version"], least):
                raise Error("%s needs %s, this would install %s" % (n, d, new[dep]["version"]))
    return [(n, files[n][1] if n in files else None, new[n]) for n in order]


def install(o, s, names, files):
    todo = plan(s, names, files)
    # all the copies first: a disk that is taken out changes nothing
    ready = [(n, path or s.fetch(p), p) for n, path, p in todo]
    for n, path, p in ready:
        m = read_manifest(path)
        if (m["name"], m["version"], m["depends"]) != (p["name"], p["version"], p["depends"]):
            raise Error("%s is not the package of the list" % path)
    for n, path, p in ready:
        s.install(path, getattr(o, "overwrite", False))
        if path.startswith(s.cache + os.sep):
            os.unlink(path)


def cmd_install(o, s):
    with s.lock():
        files, names = {}, []
        for a in o.packages:
            if is_file(a):
                m = read_manifest(a)
                files[m["name"]] = (m, os.path.abspath(a))
                a = m["name"]
            names.append(a)
        install(o, s, names, files)


def cmd_upgrade(o, s):
    with s.lock():
        repo = s.available()
        for n in o.packages:
            if n not in s.installed:
                raise Error("%s is not installed" % n)
        names = [n for n in o.packages or sorted(s.installed) if n in repo
                 and version_key(repo[n]["version"]) > version_key(s.installed[n]["version"])]
        if not names:
            print("nothing to upgrade")
        install(o, s, names, {})


def cmd_remove(o, s):
    with s.lock():
        for n in o.packages:
            if n not in s.installed:
                raise Error("%s is not installed" % n)
            if n in ESSENTIAL:
                raise Error("%s: PrismOS does not start without it" % n)
        for n, m in s.installed.items():
            for d in m["depends"]:
                dep = DEPENDS.fullmatch(d)[1]
                if dep in o.packages and n not in o.packages:
                    raise Error("%s needs %s" % (n, dep))
        for n in dict.fromkeys(o.packages):
            s.remove(n)


def cmd_list(o, s):
    for n, m in s.installed.items():
        print("%-20s %-14s %s" % (n, m["version"], m["description"]))


def cmd_search(o, s):
    for n, p in sorted(s.available().items()):
        if o.word.lower() in (n + " " + p["description"]).lower():
            old = s.installed.get(n)
            print("%-20s %-14s %s%s" % (n, p["version"], p["description"],
                                        " [installed: %s]" % old["version"] if old else ""))


def one(s, arg):
    if is_file(arg):
        return read_manifest(arg)
    if arg not in s.installed:
        raise Error("%s is not installed" % arg)
    return s.installed[arg]


def cmd_info(o, s):
    if not is_file(o.package) and o.package not in s.installed and s.repos():
        p = s.available().get(o.package)
        if p is None:
            raise Error("%s: no such package" % o.package)
        size, what = p["size"], "package"
    else:
        p = one(s, o.package)
        size, what = sum(f.get("size", 0) for f in p["files"]), "size"
    for k, v in (("name", p["name"]), ("version", p["version"]), ("arch", p["arch"]),
                 ("description", p["description"]), ("depends", " ".join(p["depends"]) or "-"),
                 (what, "%.1f MiB" % (size / (1 << 20)))):
        print("%-12s %s" % (k, v))


def cmd_files(o, s):
    for f in one(s, o.package)["files"]:
        if f["type"] != "dir":
            print("/" + f["path"] + (" -> " + f["target"] if f["type"] == "link" else ""))


def cmd_owner(o, s):
    full = os.path.abspath(o.path)
    # /bin/x is /usr/bin/x
    full = os.path.join(os.path.realpath(os.path.dirname(full)), os.path.basename(full))
    inside = os.path.relpath(full, s.root)
    name = s.owners().get(inside)
    if not name:
        raise Error("%s belongs to no package" % o.path)
    print(name)


def cmd_check(o, s):
    bad = 0
    for n in o.packages or sorted(s.installed):
        for f in one(s, n)["files"]:
            p = s.path(f["path"])
            if f["type"] == "dir":
                what = None if os.path.isdir(p) else "missing"
            else:
                what = None if s.same(f) else "changed" if os.path.lexists(p) else "missing"
            if what:
                print("%s: /%s: %s" % (n, f["path"], what))
                bad += not settings(f["path"]) or what == "missing"
    if bad:
        raise Error("%d files are not those of their package" % bad)


def main(argv):
    ap = argparse.ArgumentParser(prog="prkg", usage=__doc__, add_help=False)
    ap.error = lambda msg: sys.exit("prkg: %s (see `prkg help`)" % msg)
    ap.add_argument("--root", default="/")
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("help", "update", "list"):
        sub.add_parser(name)
    for name in ("install", "remove"):
        sub.add_parser(name).add_argument("packages", nargs="+")
    for name in ("upgrade", "check"):
        sub.add_parser(name).add_argument("packages", nargs="*")
    for name in ("install", "upgrade"):
        sub.choices[name].add_argument("--overwrite", action="store_true")
    for name in ("info", "files"):
        sub.add_parser(name).add_argument("package")
    sub.add_parser("search").add_argument("word", nargs="?", default="")
    sub.add_parser("owner").add_argument("path")
    sub.add_parser("index").add_argument("dir")
    sub.choices["index"].add_argument("--key")
    sub.add_parser("keygen").add_argument("file")
    b = sub.add_parser("build")
    b.add_argument("tree")
    b.add_argument("--name", required=True)
    b.add_argument("--version", required=True)
    b.add_argument("--description", default="")
    b.add_argument("--depends", default="")
    b.add_argument("--arch", default=ARCH)
    b.add_argument("-o", dest="output", default=".")
    for p in sub.choices.values():
        p.error = ap.error
    if not argv or argv[0] in ("-h", "--help", "help"):
        print(__doc__.strip())
        return 0
    o = ap.parse_args(argv)
    try:
        if o.cmd in ("build", "index", "keygen"):
            globals()["cmd_" + o.cmd](o)
        else:
            globals()["cmd_" + o.cmd](o, System(o.root))
    except (Error, OSError) as e:
        print("prkg: %s" % e, file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        print("prkg: stopped", file=sys.stderr)
        return 130
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
