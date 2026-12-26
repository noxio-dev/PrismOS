#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
Boot the dev image under QEMU and use git in it: commits, branches, merges,
packs, clones, submodules, and with ONLINE=1 clones over HTTPS.

    tests/git_test.py build/prismos-dev.img [qemu]
"""
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from boot_test import run_vm                         # noqa: E402
from dev_test import SHELL_PROMPT, verbose_variant   # noqa: E402
from qemu_common import kvm_flags                    # noqa: E402

GUEST = r"""#!/bin/sh
# Each check is a function: its output is only shown when it fails.
export GIT_AUTHOR_NAME=Test GIT_AUTHOR_EMAIL=test@localhost
export GIT_COMMITTER_NAME=Test GIT_COMMITTER_EMAIL=test@localhost
export GIT_PAGER=cat GIT_TERMINAL_PROMPT=0 GIT_CONFIG_GLOBAL=/root/gittest.conf
W=/root/gittest; rm -rf $W; mkdir -p $W
git config --global init.defaultBranch main
git config --global protocol.file.allow always
git config --global advice.detachedHead false
check() {
	t0=$(date +%s)
	if (set -e; cd $W; "$1") > $W/log 2>&1; then echo "GIT-OK $1 $(($(date +%s) - t0)) s"
	else echo "GIT-BAD $1"; tail -n 15 $W/log; fi
}
version() { git --version | grep 'git version'; }
many_args() { mkdir m; i=0; while [ $i -lt 300 ]; do : > m/argument$i; i=$((i + 1)); done; ls m/* | wc -l | grep 300; }
commit() {
	git init a; cd a
	i=0; while [ $i -lt 200 ]; do echo "file $i" > f$i; i=$((i + 1)); done
	mkdir d; ln -s ../f1 d/link; printf '#!/bin/sh\n' > run; chmod +x run
	git add .; git commit -m first
	test "$(git ls-files | wc -l)" = 202
	git ls-files -s run | grep ^100755; git ls-files -s d/link | grep ^120000
	test -z "$(git status --porcelain)"
}
diff_log() {
	cd a; echo changed >> f3
	git diff | grep '^+changed'; git commit -am second
	test "$(git rev-list --count HEAD)" = 2; git log --stat | grep 'f3 | 1 +'
	git grep -n 'file 19[0-9]$' | wc -l | grep 10
}
merge() {
	cd a; git switch -c side; echo side > f5; git commit -am side
	git switch main; echo main > f6; git commit -am main
	git merge -m merged side; test "$(cat f5 f6)" = "side
main"
	git switch -c clash HEAD~1; echo other > f5; git commit -am other
	if git merge main; then false; fi
	grep '<<<<<<<' f5; git merge --abort; git switch main
}
rebase() {
	cd a; git switch -c topic HEAD~1; echo t > topic; git add topic; git commit -m topic
	git rebase main; test "$(git merge-base main topic)" = "$(git rev-parse main)"
	git switch main
}
stash() { cd a; echo wip >> f9; git stash; test -z "$(git status --porcelain)"; git stash pop; git diff | grep '^+wip'; git restore f9; }
pack() { cd a; git repack -adf --threads=2; git gc --prune=now; git fsck --full --strict; git count-objects -v | grep 'packs: 1'; }
clone() {
	git clone file://$W/a b; cd b; test "$(git rev-parse HEAD)" = "$(git -C ../a rev-parse HEAD)"
	git clone --depth 1 file://$W/a ../shallow
}
push() {
	git init --bare c.git; cd b; git remote add c $W/c.git; echo p > pushed; git add pushed
	git commit -m pushed; git push c main; test "$(git -C ../c.git rev-parse main)" = "$(git rev-parse HEAD)"
	git pull --ff-only c main
}
hook() { cd b; printf '#!/bin/sh\necho hooked > %s/hooked\n' $W > .git/hooks/post-commit; chmod +x .git/hooks/post-commit; git commit --allow-empty -m h; grep hooked $W/hooked; }
submodule() { cd b; git submodule add $W/c.git sub; git commit -m sub; git clone --recursive $W/b ../r; test -f ../r/sub/pushed; }
worktree() { cd a; git worktree add ../wt side; test "$(cat ../wt/f5)" = side; git worktree remove ../wt; }
archive() { cd a; git archive HEAD | tar -t | grep '^f199$'; git bundle create ../x.bundle --all; git bundle verify ../x.bundle; }
https() { git clone https://github.com/octocat/Hello-World.git hw; test -f hw/README; }
https_big() { git clone --depth 1 https://github.com/git/git.git gg; cd gg; test -f Makefile; git fsck; test -z "$(git status --porcelain)"; }
for c in "$@"; do check $c; done
rm -rf $W /root/gittest.conf
echo "GIT-END"
"""

CHECKS = ("version many_args commit diff_log merge rebase stash pack clone push hook "
          "submodule worktree archive").split()


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    checks = CHECKS + (["https", "https_big"] if os.environ.get("ONLINE") else [])
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    image = verbose_variant(build, int(os.environ.get("DEV_ROOT_SIZE", "2048")),
                            {"usr/bin/gittest": GUEST})
    qemu = sys.argv[2] if len(sys.argv) > 2 else "qemu-system-x86_64"
    cmd = [qemu] + kvm_flags() + [
        "-snapshot", "-m", "1G", "-smp", "2", "-display", "none", "-no-reboot",
        "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser",
        "-netdev", "user,id=net0",
        "-device", "virtio-net-pci,netdev=net0,disable-modern=on",
        "-device", "ahci,id=ahci0",
        "-drive", "id=boot,file=%s,format=raw,if=none" % image,
        "-device", "ide-hd,drive=boot,bus=ahci0.0"]
    text, _ = run_vm(cmd, [(SHELL_PROMPT, "gittest " + " ".join(checks) + "\r", 1)],
                     ["GIT-END"], 300, autologin=True)
    good = set(re.findall(r"GIT-OK (\w+)", text))
    bad = [c for c in checks if c not in good]
    if bad:
        print("\nFAIL:", *bad)
        sys.exit(1)
    print("\ngit: %d/%d checks passed" % (len(checks), len(checks)))


if __name__ == "__main__":
    main()
