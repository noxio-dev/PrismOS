# prkg, the package manager

`prkg` installs `.prkg` packages on a running PrismOS. (`prism` is something
else: it compiles the programs of `usr/pkg` and puts them in the image.)

```
prkg install ./meson-1.13.1-1-x86_64.prkg   # a file
prkg update && prkg install meson           # from a repository
prkg list | info | files | owner | check | upgrade | remove       # prkg help
```

## Making packages

```
prkg build <tree> --name hello --version 1.0-1 --description "..." --depends "a b>=2"
make prkgs                          # the programs compiled on Linux
make prkgs FROM=build/selfbase      # all that PrismOS compiled (after make bootstraptest)
make prkgs PRKGS="meson perl" RELEASE=2
```

The second gives 56 packages, all that the image has and more: the boot loader,
the kernel, the C library, the compilers, X, GTK and XFCE, with the headers and static libraries.
They save compiling: `llvm-rust` is the LLVM that rustc is built on (copy
`/usr/lib/llvm-rust` to `build/llvm-prismos`). `tools/mkprkgs.py` has the list.
A package depends on what the normal image lacks only, but for `base`: with what
it needs, a system that starts and installs the rest. Alpine's programs
(`/usr/linux`) are in none.

`<tree>` is laid out like `/`. `/bin`, `/sbin` and `/lib` are links: use `usr/`.

## A directory of packages

`make prkgs` leaves the packages and their `index.json` in `build/prkgs`; `prkg
index <dir>` makes the index of any directory. Put it on a disk that PrismOS
mounts and name it in `/etc/prkg.conf`; `prkg install <name>` then finds the
package and what it depends on:

```
repo /mnt/packages
```

The index has the SHA-256 of each package, which finds a damaged file.

## A web server

Any server of plain files will do. Its index must be signed, so that whoever
takes the server, or the network, cannot send other packages:

```
prkg keygen ~/.config/prkg/prismos.key                 # once; prints the public key
make prkgs FROM=build/selfbase KEY=~/.config/prkg/prismos.key
python3 tools/prkg.py index build/prkgs --key ~/.config/prkg/prismos.key   # only the index again
```

Send the packages first, then `index.json` and `index.sig`. In `/etc/prkg.conf`:

```
repo https://www.cerocraft.fr/prkg <public key>
```

`prkg update` refuses a list that this key did not sign (Ed25519), or older than
the last one it took; `prkg install` refuses a file that is not the list's. The
secret key stays off the server and out of git: without it no new list can be
signed, and whoever has it can sign any. To change it, change the line on every
machine. `curl` downloads and checks HTTPS; `openssl` is needed to sign only.

## The kernel

`prkg upgrade` replaces it like the rest: signed list, checksum, one rename.
Before, the kernel that runs, which is known to work, and its modules are copied
to `/boot/kernel.old`:

- "Previous kernel" in the boot menu starts it, with its modules;
- when the new kernel does not load, the loader takes the previous one by itself.
  A kernel that loads and then stops needs the menu;
- a kernel that never ran takes nobody's place there: two bad updates in a row do
  not lose the good one.

`kernel`, `loader`, `libc` and `base` cannot be removed. `/boot/loader.conf` and
the files of `/root` and `/home` are kept like those of `/etc`. `loader` updates
the menu; its code on the disk (`/usr/lib/prismos/boot`) is written by an
installer only. `make kernelupdatetest` tests all this.

## A system from packages

`make run-prkgs` downloads the packages, makes a disk image and starts it: nothing
is compiled. The image stays, with what is changed inside; `make prkgimage` makes
it again, up to date, and downloads only what is new. `tools/prkgimage.py base`
makes a small one, and `--repo build/prkgs` takes the packages from here.

By hand: the links `/bin`, `/sbin`, `/lib` and `/lib64` to `usr/` in an empty
directory, `etc/prkg.conf`, `prkg --root <dir> update` and `install`, then
`/usr/lib/prismos/mkimage.py`. `make fromprkgstest` boots such disks.

## The format

A `.prkg` is a gzip-compressed tar. Its first member, `.PRKG/manifest.json`,
gives the name, version, architecture, dependencies and, for each file, its
path, mode, size and SHA-256; the regular files follow in the same order. The
same tree gives the same package, with the same gzip.

## What an install does

- Files are written beside their place, checked, then renamed. A damaged package
  changes nothing; after a power cut, the same command ends the work.
- A file of another package is never replaced. A file that belongs to no package
  (the image's own) is replaced only with `--overwrite`, and removing the
  package later does not bring it back.
- The files of the image belong to no package: to install over them, `prkg install
  --overwrite xfce`. In the dev image, remove `/usr/lib/rustlib` before
  `rust`: its std has other file names, and rustc would find two.
- A file of `/etc` that was changed stays; the new one is put beside it as
  `.prkg-dist`.
- Everything belongs to root. Packages run no script.

The state is in `/var/lib/prkg`. `make prkgtest` tests all this on the host,
and `make selfprkgtest ALL=build/prkgs` installs every package on PrismOS, reboots
on them and runs their programs.
