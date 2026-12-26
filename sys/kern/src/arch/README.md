# Kernel architecture layer

Everything that depends on the CPU architecture or on the PC platform lives
in one directory per port:

    src/arch/mod.rs      selects the port from `target_arch` and re-exports it
    src/arch/amd64/      x86-64 PC (the reference port)
    src/arch/arm64/      to write -- selected for `target_arch = "aarch64"`

The portable kernel (`mem/`, `user/`, `fs/`, `net/`, `drm/`, `hw/`, `lib/`,
`shell/`, ...) names things `crate::arch::<module>::<item>` and never spells
the architecture.  A port is "a directory that provides the modules below
with these names".

## Adding arm64

1. `mkdir src/arch/arm64`, write `mod.rs` (`pub mod ...;` for the modules
   below, and `pub use <frame type> as TrapFrame;`).
2. Write `src/arch/arm64/linker.ld` (`build.rs` picks it for aarch64 and
   fails with a clear message if it is missing).
3. In `.cargo/config.toml` switch `build.target` (or pass `--target`) to
   `aarch64-unknown-none-softfloat` and add its `rustflags` stanza (the
   commented one is a starting point).
4. `cargo check --target aarch64-unknown-none-softfloat` and follow the
   errors: each one is a missing item of the contract below, or one of the
   known couplings listed at the end.

## The contract (what `crate::arch::*` must provide)

| module      | items |
|-------------|-------|
| `irq`       | `IrqFlags`, `IrqGuard`, `enabled`, `save_disable`, `restore`, `enable`, `disable`, `halt`, `wait` (enable + sleep, atomically), `idle_wait` (same, masked again afterwards), `park() -> !`, `halt_forever() -> !`, `msi_message(vector) -> (addr, data)`, `arm_timer_at(ns)`, `unmask_legacy(irq)` |
| `cpu`       | `hwcap() -> u64` (ELF `AT_HWCAP`), `frame_pointer() -> u64` (chain: `[fp]` = caller's fp, `[fp+8]` = return address) |
| `context`   | `SavedCtx` (+ `ZERO`, `new_on_stack(top)`), `switch_ctx(cur, next)`; the first switch to a new context must land in `user::process::proc_start` |
| `usermode`  | `init`, `ready`, `set_kstack_top`, `set_user_thread`, `set_fs_base`, `set_user_gs_base` (the user TLS registers), `set_gs_for_cpu`, `user_frame`, `iretq_to_user` (first drop to user mode), `USER_CS_RPL3`, `USER_DS_RPL3`, and the self-test `PROGRAMS: &[Prog]` (may be empty) |
| `mmu`       | `root`/`set_root`, `flush_page`, `fault_addr`, `enable_nx`, `enable_write_combining`, `has_1g_pages` |
| `fpu`       | `FpuState` (`new`, `reset`, `snapshot`, `as_bytes`, `save`, `restore`), `init_cpu` |
| `entropy`   | `cycle_counter`, `has_hw_rng`/`hw_rng64`, `has_hw_seed`/`hw_seed64` (answer `false`/`None` if absent) |
| `clock`     | `now_ns`, `precise`, `init`, ... (nanosecond clock; x86: TSC/HPET/PIT) |
| `serial`    | boot UART: `init`, `present`, `write_byte`, `has_byte`, `pop_rx`, `on_irq` |
| `rtc`       | `read() -> Option<DateTime>` |
| `pci`       | `cfg_read32`, `cfg_write32` (x86: ports 0xCF8/0xCFC; arm64: ECAM) |
| `power`     | `restart`, `restart_chipset`, `power_off` |
| `string`    | `memcpy`, `memmove`, `memset` (`#[no_mangle]`) |
| `signal`    | the signal frame: `SIGRET_SIZE`, `sigreturn_addr(frame)`, `build_frame(frame, &SigSetup) -> Option<SigBuilt>`, `enter_handler(frame, &SigSetup, &SigBuilt)`, `restore(frame, raw) -> Option<(TrapFrame, mask)>` (types in `user/signal.rs`; the port owns the `ucontext` layout, the saved registers / FP state and how the handler is entered) |
| `smp`       | `current_cpu`, `init`, `snapshot`, `ipi_ping_all` |
| `shell`     | `COMMANDS: &[Cmd]` (port-specific debug commands; may be empty) |
| `ktest`     | `TESTS: &[Test]` (port-specific in-kernel tests; may be empty) |
| `vga`       | text console (`Vga`); an arm64 port provides a stub whose `new()` is never used, or the console gets a `cfg` |
| root        | `TrapFrame` (the saved register state of an interrupted context) |

The rest of `arch/amd64/` (`gdt`, `idt`, `tss`, `intr`, `io`, `regs`, `pic`,
`pit`, `apic`, `hpet`, `acpi`, `vm`) is x86 internals that only the x86 port
uses.  `hw/tick.rs` is the portable tick counter and uptime: the port's timer
interrupt must end in `hw::tick::on_tick(from_user)` and be programmed for
`hw::tick::HZ`.

## Boot order (see `main.rs`)

`irq::disable` -> hypervisor / CPU detection -> descriptor tables and
interrupt controller -> tick timer -> serial -> `usermode::init` ->
firmware tables -> `clock::init` -> interrupt controller / APIC and timer
calibration -> `irq::enable` -> `smp::init`.  `kmain` in `main.rs` still
interleaves these x86 steps with portable ones; an arm64 port will either
branch there on `cfg(target_arch)` or this sequence gets folded into a single
`arch::init()` (not done: it changes the boot log order).

## Known couplings that are NOT separated yet

Left in place on purpose; they are the work an arm64 port has to face first:

* **`TrapFrame` fields.**  `TrapFrame` is an alias of x86's `IsrFrame`
  (`rax`, `rip`, `rsp`, `rflags`, `cs`/`ss`, `vector`, `errcode`...).
  `user/syscall.rs`, `linux/syscall.rs`, `user/process.rs` (fork, exec,
  wait), `user/signal.rs` and `mem/vmm.rs::handle_page_fault` read and write
  those fields directly.  Needs accessor methods (`syscall_nr()`, `arg(n)`,
  `set_ret()`, `pc()`, `sp()`...) on the frame, per port.
* **Signal frames** are behind `arch::signal` now (see the contract).  Still x86: the trampoline machine code on the `USER_SIGCODE` page (`user/elf.rs`, `user/sysc.rs`); arm64 needs `mov x8, #139; svc #0`.
* **Page-table format** (`mem/vmm.rs`): the 4-level x86-64 PTE bits, PML4
  split between user and kernel half, PAT.  Only the root/TLB/NX/WC
  primitives are behind `arch::mmu`; the entry format is not.
* **ABI constants** (`user/syscall.rs`, `linux/`): the syscall numbers are the
  Linux x86-64 table, `arch_prctl` is x86-only (the arm64 equivalent is the
  `TPIDR_EL0` register: implement `set_fs_base` with it and keep the syscall
  or drop it).  User-space layout constants (`USER_CODE_BASE`, ...) are in
  `mem/vmm.rs`.
* **Legacy PC drivers in `hw/`:** `kbd.rs` (i8042 half), `../modules/virtio_net` (I/O
  port BAR) and `hal.rs`'s `io_rd*/io_wr*` use `arch::io` port instructions.
  They only make sense on x86; an arm64 build needs them behind `cfg` or the
  i8042 half split from the keyboard engine.
* **Boot protocol** (`boot.rs`, `sys/boot/`): the loader's `BootInfo`
  (BIOS/UEFI, VGA text flag, ACPI RSDP) is the x86 PC loader's.  arm64 needs
  its own entry (`_start` in the port, device tree or UEFI) filling the same
  `BootInfo`.
* **`console/console.rs`** fans out to `arch::vga::Vga`; and `main.rs::kmain`
  names `pic`/`pit`/`apic`/`hpet`/`gdt`/`idt` directly (see boot order).
* **Linker script**: `arch/amd64/linker.ld` (`KERNBASE = 0xFFFFFFFF80000000`,
  loader-defined layout) is the x86 one; `arch/amd64/boot/` holds an old
  unused 32-bit hello-world (`locore.S`, `main.c`, `kernel.ld`) moved there
  untouched.
