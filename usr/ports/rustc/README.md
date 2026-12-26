# rustc — a cross Rust compiler for PrismOS

```
ports/rustc/
├── build.sh              fetch → patch → check → compiler or std → stage → test
├── patch_std.py          std's per-system lists learn `prismos`
├── check_abi.py          the libc module against mlibc's headers
├── cmake/                 what cmake has to know about PrismOS (llvm stage)
├── prism-rustc-ld        the linker rustc calls (static PIE on libc.a)
├── overlay/
│   ├── base_prismos.rs             compiler: base target options
│   ├── x86_64_unknown_prismos.rs   compiler: the tier-3 target
│   ├── libc_prismos_mod.rs         libc crate: types, constants, functions
│   └── libc_mlibc_{mod,unistd}.rs  libc crate: the mlibc environment
├── rusttest/rusttest.rs  std's PrismOS-dependent parts, one PASS/FAIL each
└── llvmtest/llvmtest.cpp LLVM used on PrismOS the way rustc uses it
```

Rust 1.100.1, running on the build host, for the target
`x86_64-unknown-prismos`: `target_os = "prismos"`, `target_env = "mlibc"`,
family `unix`. The result goes to `build/rustc-out` and is not in the image.

## Usage

```
make mlibc                                  # first: toolchain and C library
make rustc                                  # what is missing or out of date
make rustc-check                            # the libc module only, seconds

build/rustc-out/bin/rustc --target x86_64-unknown-prismos \
        -C linker=build/rustc-out/bin/prism-rustc-ld hello.rs
cargo --config build/rustc-out/cargo.toml build --target x86_64-unknown-prismos
```

The compiler includes LLVM: hours on a small machine, ~25 GB of disk. It is
built once; it is only built again when `overlay/base_prismos.rs` or
`overlay/x86_64_unknown_prismos.rs` change. Everything else needs std alone:

```
sh usr/ports/rustc/build.sh --jobs 2 stage std
sh usr/ports/rustc/build.sh stage stage
sh usr/ports/rustc/build.sh stage test      # build/rustc-out/rusttest
make rusttest                               # run it on PrismOS in QEMU
```

## LLVM for PrismOS

The first half of rustc running on PrismOS itself:

```
sh usr/ports/rustc/build.sh --jobs 1 stage llvm     # build/llvm-prismos/lib
sh usr/ports/rustc/build.sh stage llvmtest
make llvmtest                                       # run it on PrismOS in QEMU
```

It takes hours; stopped, it resumes where it was. It needs the compiler stage's
host LLVM (for `llvm-tblgen` and `llvm-config`), builds x86 only, and only the
libraries rustc links. LLVM's sources are not changed: `-D__managarm__` selects
the code LLVM already has for another mlibc system.

`make llvmtest` passes: on PrismOS, LLVM parses and optimizes two modules in two
threads and writes their object files, PrismOS's `ld` links them, the program
runs. For C++ programs `prism-rustc-ld` puts libc after libstdc++: mlibc has an
`operator delete` of its own that aborts.

## The libc module

Rust reads no C header, so `overlay/libc_prismos_mod.rs` repeats mlibc's
types and constants. mlibc's values are not Linux's (`O_RDONLY` is 1), and a
wrong one is silent. After any change to mlibc's abi-bits or to that file,
run `make rustc-check`: it asks the C compiler for every constant, size and
offset, and rustc for the same ones.

## Status

- The compiler and std build. `rusttest` passes 11/11 on PrismOS in QEMU
  (`make rusttest`): files, directories, threads and locks, timeouts,
  thread-locals, unwinding, processes, pipes, Unix and TCP sockets.
- `prism-rustc-ld` has every program call `_init`: mlibc does not in a static
  program, and libgcc's unwinder then finds no table ("failed to initiate
  panic, error 5"). Static C++ programs probably have the same problem (untested).

## Known gaps

- `rustc` and `cargo` on PrismOS itself: LLVM works there (above), rustc itself
  is not built for PrismOS yet.
- Programs are static; `dylib` and `proc-macro` crates for the target are not
  supported by `prism-rustc-ld`.
- crates.io's `libc` does not know PrismOS: a crate that depends on it needs
  `[patch.crates-io] libc = { path = "build/rustc-src/libc-0.2.189" }`, and
  crates with per-system lists of their own (mio, rustix, nix…) need a port.
- Thread names are not kept, and a stack overflow is a plain SIGSEGV.
