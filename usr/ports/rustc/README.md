# rustc — a simple (untested) port

```
ports/rustc/
├── build.sh                  fetch → patch → configure → build → stage
└── overlay/
    ├── base_prismos.rs       compiler: base target options (os=prismos, env=mlibc, unix)
    ├── x86_64_unknown_prismos.rs   compiler: the tier-3 target
    ├── libc_mlibc_mod.rs     libc crate: src/new/mlibc/mod.rs
    └── libc_mlibc_unistd.rs  libc crate: src/new/mlibc/unistd.rs
```

**Status: written, never run.** Nothing here was built or tested.

## What it does

Builds Rust 1.100.1's compiler (stage 1, on the build host) taught a new
target, `x86_64-unknown-prismos`, plus `std` for it on top of mlibc. The
result in `build/rustc-out` is a cross compiler:

```
build/rustc-out/bin/rustc --target x86_64-unknown-prismos hello.rs
```

linked through `build/toolchain/usr/bin/x86_64-prismos-gcc`.

## How the target is wired

Modelled on Managarm's mlibc target (same libc):

- `Os::Prismos` (`target_os = "prismos"`) and the existing `Env::Mlibc`
  (`target_env = "mlibc"`), family `unix`, PIE, full RELRO, TLS.
- libc crate 0.2.189 (the one std 1.100.1 pins) is vendored and patched:
  `src/unix/prismos/mod.rs` is **copied from the Redox module** as a
  starting point, and `src/new/mlibc/` provides `unistd` like relibc does.
  `library/Cargo.toml` gets a `libc = { path = ... }` patch.

## Known gaps — expect to fix these first

1. **libc module is a placeholder.** Struct layouts (`stat`, `dirent`,
   `termios`, `pthread_*`, `sigaction`…) and constants (`O_*`, `E*`,
   `SIG*`, `AT_*`) come from Redox and must be checked against
   `usr/ports/mlibc` abi-bits.
2. **std's per-OS cfg lists** (`library/std/src/sys`, `library/std/build.rs`,
   `unwind`, `backtrace`) may not mention `prismos`; the first build will
   say where.
3. **Possible exhaustive `match` on `Os`** inside the compiler.
4. **Unwinding:** whether the sysroot has libgcc_s/libunwind is unchecked;
   `panic=abort` may be needed first.
5. **rustc on PrismOS itself** (a native compiler) is not attempted: it
   needs a cross-built LLVM and `libstd` features (threads, mmap, dlopen)
   to be solid first.
6. The `llvm_target` is `x86_64-unknown-prismos`; LLVM treats the unknown
   OS generically.
7. The `stage` copy step guesses bootstrap's output layout.

## Usage

```
make mlibc                       # prerequisite: toolchain + libc
sh usr/ports/rustc/build.sh      # ~25 GB disk, LLVM is built
```
