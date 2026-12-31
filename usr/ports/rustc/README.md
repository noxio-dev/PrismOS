# rustc — a cross Rust compiler for PrismOS

```
ports/rustc/
├── build.sh              fetch → patch → check → compiler or std → stage → test
├── patch_std.py          std's per-system lists learn `prismos`
├── patch_rustc.py        the compiler that runs on PrismOS: sources and crates
├── patch_cargo.py        the same for cargo
├── port_tree.py          what those two share
├── crates/               small replacements: ctrlc (rustc), rustix (cargo)
├── check_abi.py          the libc module against mlibc's headers
├── cmake/                 what cmake has to know about PrismOS (llvm stage)
├── prism-rustc-ld        the linker rustc calls (static PIE on libc.a)
├── rust-ld               the same on PrismOS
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
family `unix`. The result goes to `build/rustc-out` and is not in the image; the rustc for PrismOS is (below).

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

## rustc for PrismOS

```
sh usr/ports/rustc/build.sh --jobs 1 stage rustc   # after llvm; build/rustc-prismos/dist
make dev                                           # it goes into the dev image
make rustctest                                     # run it on PrismOS in QEMU

# a part of it:
CARGO_PACKAGES="-p rustc_middle" sh usr/ports/rustc/build.sh --jobs 1 stage rustc
```

It takes about 50 minutes and 1.3 GB of memory with one job. Work done is kept in
`build/rustc-prismos`; stopped, it resumes at the crate it was at.

`make rustctest` passes: on PrismOS, rustc compiles a program that uses
collections, a thread and a caught panic, `rust-ld` links it with PrismOS's
`ld`, and it runs, with and without `-O`. With the kernel's `core` it takes 360 MB of the dev image; the
normal image does not have it.

It does not use rustc's bootstrap, which would rebuild the host's compiler and
LLVM first: cargo builds a copy of the compiler with the host's stage1.
`patch_rustc.py` makes that copy. The compiler becomes one static program (the
driver is no shared library), finds its sysroot from its own path, calls
`rust-ld`, and four crates learn PrismOS; `ctrlc` is replaced, Ctrl-C ends rustc
without it. It has the version string of the host's rustc, or it would refuse the
std built by that one.

## cargo for PrismOS

```
CHECK=1 sh usr/ports/rustc/build.sh --jobs 1 stage cargo    # types only, minutes
sh usr/ports/rustc/build.sh --jobs 1 stage cargo            # after stage rustc
make dev                                                    # into the dev image
make cargotest                                              # ONLINE=1: crates.io
```

cargo 0.101 whole, network and git included. curl, libgit2, libssh2, nghttp2,
zlib and SQLite are compiled from their crates, OpenSSL is the openssl port's
(`build/openssl-out`). `patch_cargo.py` teaches two crates PrismOS and puts
`crates/rustix`, the dozen functions cargo's crates call, in the place of rustix.
It takes about 17 minutes and 1.8 GB of memory with one job; `cargo` is 33 MB.

`make cargotest` passes: on PrismOS, cargo builds a project with a library and a
build script, runs it, finds nothing to do the second time, runs `cargo test`,
and with `ONLINE=1` fetches a crate from crates.io.

## Procedural macros

rustc for PrismOS is a program on `libc.so`, because it loads the procedural
macros it compiles: `serde_derive` and its dependencies build there and a
program that uses them runs. A macro that panics is reported as an error of the
crate, not of rustc. `make rustctest` compiles three macros and checks this.

## rustc and cargo, built on PrismOS

`build.sh`'s `llvm`, `std`, `rustc` and `cargo` stages also run on PrismOS, with
the image's own rustc, `rust-ld` and CMake (`make selfrusttest`: the parts `llvm`
and `rust` of `tests/base_on_prismos_test.py`, 6 GB of memory). With one processor
that is two minutes for std, 42 for rustc and 16 for cargo; LLVM is the longest.
LLVM's 66 archives and programs all have exactly the code size of Linux's.
The rustc and cargo made there on that LLVM have 0.001 % and 0.005 % less code
than Linux's and pass `rustctest` and `cargotest`, macros included.

There is no `x.py` on PrismOS: `std` is built by cargo alone, with x.py's flags.

## The kernel, on PrismOS

`make selfkerneltest` passes: the working tree is copied into the dev image,
`make kernel` runs there, the machine reboots on the kernel it
built. The `std` stage builds `core` and `alloc` for `x86_64-unknown-none`, and
`/root/.cargo/config.toml` in the image names `ld` as the linker (rustc's own
choice, `rust-lld`, is not there). On the build host the same tools need
1 min 30 and 754 MB for one pass; `make kernel` does two.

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

- No `rustdoc` on PrismOS: `cargo test` ends with an error at the doc tests of a
  library (`cargo test --lib` does not run them).
- Programs are static unless they are linked with `-C link-arg=-dynamic`, which
  puts them on `libc.so` and lets them `dlopen` a `cdylib`. `dylib` crates (a
  shared std) are not supported: each shared library has its own std, so a
  panic must not cross from one to the other.
- crates.io's `libc` does not know PrismOS: a crate that depends on it needs
  `[patch.crates-io] libc = { path = "build/rustc-src/libc-0.2.189" }`, and
  crates with per-system lists of their own (mio, rustix, nix…) need a port.
- Thread names are not kept, and a stack overflow is a plain SIGSEGV.
