# Userspace built with the PrismOS toolchain (phase 4.4)

`build.sh` cross-builds GNU make 4.4.1, coreutils 9.5, diffutils 3.10,
findutils 4.10.0 and pkg-config 0.29.2 for `x86_64-prismos`, with the same
`prism-cc` driver as `ports/binutils` (static PIEs, stripped under the
loader's 4 MiB cap).

| package    | image path |
|------------|------------|
| make       | `/usr/bin/make` |
| pkg-config | `/usr/bin/pkg-config` |
| coreutils  | `/usr/bin/coreutils` + a symlink per program |
| diffutils  | `/usr/bin/{diff,cmp,diff3,sdiff}` |
| findutils  | `/usr/bin/{find,xargs}` |

Everything is in `/usr/bin`; BusyBox is still built whole but the image only
links the applets whose name no GNU program owns.

    make userland          # or: sh ports/userland/build.sh [--only pkg]

**Status: untested.** Written without network access to the GNU mirrors, so
no build has run. Expect to adjust configure flags; the per-program syscall
diet in `verify.sh` is not declared yet (take it from a `prism_emu` trace).