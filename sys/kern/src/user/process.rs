// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Phase 2.2 -- processes: the PCB, kernel stacks and the context switch.
//
// A process is one user program plus the kernel state needed to run it:
//
//   * the PCB (`Process`): pid, name, state, outcome, its `AddressSpace`
//     (own PML4, kernel half shared), its own kernel stack, and the saved
//     kernel context used by the switch;
//   * kernel stacks: every process gets a private 16 KiB stack (allocated
//     from the kernel heap, which lives in the shared kernel half, so it is
//     reachable whichever CR3 is loaded).  All traps coming from the process
//     land on it (TSS.RSP0 / gs:[0]), so a suspended process keeps its whole
//     interrupt/syscall frame intact and resumes exactly where it stopped;
//   * the context switch (`switch_ctx`): callee-saved registers + RSP +
//     RFLAGS, the classic cooperative switch.  The CPU-side state (CR3,
//     TSS.RSP0, current-process pointer) is re-published by whoever performs
//     the switch, *before* the asm switch, which is safe because the kernel
//     half is mapped in every address space.
//
// Scheduling (phase 2.3): preemptive, strict priority + round-robin.
//
//   * priorities: `PRIO_LEVELS` levels, 0 is the best.  The CPU always goes
//     to the best ready process; inside a level, those with credit (they
//     slept more than they ran, see `rank`) go before those that compute,
//     and equals take turns in table order.  A lower level only runs when
//     no better process is ready (strict priority: a never-yielding high
//     priority process starves the others until its watchdog budget runs
//     out);
//   * time slice: `SLICE_TICKS` ticks (20 ms at 100 Hz).  The LAPIC timer
//     tick (tick::on_tick -> `on_tick` below) charges the running process and,
//     when its slice is used up or a strictly better process became ready,
//     switches away from inside the interrupt frame -- the whole trap frame
//     stays on the process's private kernel stack, exactly like a `yield`;
//   * sleep / wakeup: `sleep(ms)` / `nanosleep` park the process
//     (`State::Sleeping`) on a clock deadline (hw::clock, nanoseconds); the
//     LAPIC timer wakes it when the deadline is up -- within microseconds in
//     one-shot mode (hw/apic.rs), on the next tick in periodic mode -- and a
//     woken process that beats the running one preempts it at once;
//   * a process also leaves the CPU with `yield` (to its own level or
//     better), ends with `exit`, or is killed by the watchdog (CPU budget in
//     ticks, charged only while it runs: sleeping is free) or by a ring 3
//     exception.
//
// The kernel is NOT preemptible: a tick that interrupted ring 3 switches, one
// that interrupted the kernel only asks for it (`RESCHED`) and the switch
// happens on the way back to ring 3 (`resched_on_exit`).  Syscalls and
// exception handlers run with IF=0 (SFMASK / interrupt gates) and kernel
// threads never enable interrupts, so no kernel data structure needs a lock
// on this single CPU.  That stops being true with SMP or kernel preemption
// (phase 1.5 / later).
//
// The shell/kernel itself is the implicit PID 0 ("main" context): it runs on
// the boot stack, `run_until_idle()` drives the run queue until every
// process is dead (idling with `sti; hlt` while the only survivors sleep),
// and returns to the caller with the outcomes.
//
// Invariants (single CPU):
//   * every context switch runs with interrupts masked, and both sides'
//     saved RFLAGS have IF=0;
//   * `CURRENT` points at the running process, or is null while the kernel
//     (shell) runs;
//   * the process table's *structure* is only changed (spawn, reap, kill)
//     with interrupts masked, because the tick walks it to wake sleepers;
//     the tick itself only flips `state` fields.
//
// FPU/SSE state (phase 2.4): the kernel is soft-float, compiled user programs
// are not, so every process carries an FXSAVE area (user/fpu.rs) that is saved
// when it leaves the CPU and restored when it gets it back.

use alloc::alloc::{alloc as alloc_raw, alloc_zeroed, dealloc, Layout};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::TrapFrame;
use crate::mem::vmm::{self, AddressSpace};
use crate::user::elf::Loaded;
use crate::arch::context::{switch_ctx, SavedCtx};
use crate::lib::stall;
use crate::arch::fpu::FpuState;
use crate::user::fd::FdTable;
use crate::user::signal::{self, SignalState, SIGCHLD, WNOHANG};
use crate::user::usermode::{self, Prog, DEFAULT_TIMEOUT_TICKS};

pub use crate::user::usermode::Outcome;

/// Kernel stack size per process.  Traps from ring 3 (syscall frame 168
/// bytes, nested interrupt frames, handler frames) must fit in it.
pub const KSTACK_SIZE: usize = 16 * 1024;

/// Number of priority levels (0 = best .. PRIO_LEVELS-1 = worst).
pub const PRIO_LEVELS: u8 = 4;
/// Level of a process spawned without an explicit priority.
pub const PRIO_DEFAULT: u8 = 2;
/// Time slice in ticks (100 Hz: 20 ms).
pub const SLICE_TICKS: u32 = 2;
/// Most CPU time a process can save up by sleeping (see `Process::credit_ns`).
const CREDIT_MAX_NS: i64 = 40_000_000;
/// What a new process starts with: enough to start quickly on a busy machine.
const CREDIT_NEW_NS: i64 = 10_000_000;
/// A process without credit that waited this long for the CPU goes first, so
/// the ones with credit cannot starve it.
const STARVED_NS: u64 = 100_000_000;
/// Longest single `sleep` in milliseconds: the shell is blocked while a
/// process sleeps, so an absurd request must not wedge the machine.
pub const MAX_SLEEP_MS: u64 = 10_000;

/// Watchdog budget meaning "no watchdog" (phase 3.3): a process spawned
/// with this many ticks (init, from the boot hand-over) and the fork /
/// execve of a userland parent run without a CPU budget -- the unix rule.
/// The kernel shell's `exec` keeps applying its 3 s default to what IT
/// spawns (containment for the kernel-console session); a userland session
/// contains its runaway programs with ^C, the tty's ISIG, not with a timer.
pub const NO_WATCHDOG: u64 = u64::MAX;

const EFAULT: i64 = 14;
const EINVAL: i64 = 22;
const ECHILD: i64 = 10;
const ENOMEM: i64 = 12;
const EAGAIN: i64 = 11;
const ENOSYS: i64 = 38;

/// Most process table entries alive at once, zombies included (the RLIMIT_NPROC
/// of this kernel).  A zombie keeps its 16 KiB kernel stack and its PCB until
/// its parent reaps it, so this is also what bounds the heap a fork()/exit()
/// loop without wait() can pin: 256 * 16 KiB = 4 MiB of the 16 MiB kernel
/// heap, the rest staying available to the kernel's own allocations.
pub const MAX_PROCS: usize = 256;

// ------------------------------------------------------------------- state

/// Life cycle of a process.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Spawned, waiting for the CPU.
    Ready,
    /// On the CPU right now.
    Running,
    /// Parked by `sleep` until `wake_ns` (a clock deadline).
    Sleeping,
    /// Parked by `wait` until a matching child dies (phase 2.5).
    Waiting,
    /// Terminated; resources freed by the reaper, outcome kept for the shell.
    Zombie,
}

/// What a process runs.  Kernel entries are for in-kernel worker/demo
/// threads; user entries describe the initial ring 3 context -- a flat
/// image started from its first byte, or (phase 2.5, `fork`) a whole
/// register frame captured at the fork point.
pub enum Entry {
    User,
    /// A `fork` child: the parent's syscall frame with rax = 0.
    UserFrame(TrapFrame),
    Kernel(fn()),
}

/// Process control block.
pub struct Process {
    /// Sequential process id (0 belongs to the kernel itself).
    pub pid: u64,
    /// Parent pid (phase 2.5): 0 for processes started by the kernel / the
    /// shell, which also adopts the orphans of dead parents.
    pub ppid: u64,
    /// Program name (shell display, `ps`); `execve` renames the process.
    pub name: String,
    /// Life cycle state.
    pub state: State,
    /// Set when the process left the stage.
    pub outcome: Outcome,
    /// Own page tables (user half); kernel threads have none.
    pub aspace: Option<AddressSpace>,
    /// Private kernel stack (kernel heap, 16 KiB, 4096-aligned).
    kstack: *mut u8,
    /// Top of the kernel stack: where traps from ring 3 land.
    kstack_top: u64,
    /// Switch bookkeeping.
    saved: SavedCtx,
    /// Thread entry, taken by the trampoline on first run.
    entry: Option<Entry>,
    /// Initial ring 3 (rip, rsp) of a user process.
    start: (u64, u64),
    /// x87 / SSE registers while the process is off the CPU.
    pub fpu: FpuState,
    /// Signal handlers / pending bits (phase 2.5).
    pub signals: SignalState,
    /// Open file descriptors (phase 2.6): fd -> shared open file
    /// descriptions (user/fd.rs).  fork copies the table (the descriptions
    /// themselves are shared), execve keeps it (minus the O_CLOEXEC ones,
    /// phase 3.1), death releases it.
    pub fds: FdTable,
    /// Current working directory (phase 3.1): absolute, normalized.  A
    /// fresh process starts from the shell's, `fork` copies it, `execve`
    /// keeps it, `chdir` changes it -- every path-taking syscall of the
    /// process resolves against it.
    pub cwd: String,
    /// Root directory (`chroot`), as an absolute path of the real tree; empty
    /// for the real root.  Inherited by fork and execve.
    pub root: String,
    /// Nice value (-20..19), what getpriority reports.  It only moves the
    /// scheduling level at the ends of its range (see `nice_level`).
    pub nice: i8,
    /// Flat NUL-separated command line (phase 3.3, for /proc/<pid>/cmdline):
    /// what `execve` received, capped at 512 bytes.  `fork` copies it,
    /// `execve` replaces it, a kernel-born process starts empty (the kernel
    /// spawner installs what it passed).
    pub argv: Vec<u8>,
    /// The binary path that was executed (phase 3.3, for /proc/<pid>/exe):
    /// absolute, set by `execve` and the boot hand-over.
    pub exe: String,
    /// Which system call ABI this process speaks (user/abi.rs): PrismOS's
    /// own numbers, or Linux's.  `execve` picks the loader from the ELF and
    /// the ABI the loader served rides on the loaded image; `fork`
    /// inherits it.  The syscall entry (user/syscall.rs) dispatches on it:
    /// a Linux number goes straight to the Linux implementation, a PrismOS
    /// number to PrismOS's own -- nothing in between.
    pub abi: crate::user::abi::Abi,
    /// File creation mask (phase 3.3): applied by `mkdir` and kept across
    /// `fork` and `execve` (POSIX).  File creation through `open` keeps the
    /// VFS's fixed mode until chmod lands (roadmap 3.4.2).
    pub umask: u16,
    /// Resource limits (getrlimit / setrlimit / prlimit64): stored and
    /// reported, copied by `fork` and `clone`.  Not enforced yet, except that
    /// the descriptor table and the user stack have fixed sizes of their own.
    pub rlim: crate::user::rlimit_core::RlimitTable,
    /// Identity (phase 3.5.3): real/effective ids and supplementary groups,
    /// plus the saved set-user/group ids.  Inherited by fork, changed by
    /// set*id and by setuid/setgid binaries at execve.
    pub cred: crate::fs::vfs::Cred,
    pub suid: u32,
    pub sgid: u32,
    /// Process group (phase 3.3.4): the processes a ^C or a SIGHUP is for
    /// as a group.  A fresh process starts as its own leader (pgid = pid);
    /// `fork` keeps the parent's group, `setsid` makes a new one.
    pub pgid: u64,
    /// Session (phase 3.3.4): the setsid leader's pid, or the inherited
    /// one.  The session is who a controlling terminal belongs to.
    pub sid: u64,
    /// Controlling terminal of the session (phase 3.3.4): 0 none, 1 the
    /// console tty, 2 the serial tty (`TIOCSCTTY`).  Inherited by `fork`
    /// (what /dev/tty resolves to), cleared by `setsid`.
    pub ctty: u8,
    /// Where the heap began: the page after the loaded image (phase 3.1).
    /// The break may shrink back to it but never below -- `brk`'s notion of
    /// "the image ends here" survives growth and shrinkage.
    pub brk_base: u64,
    /// Program break (phase 3.1): the first byte past the heap.  `brk`
    /// grows / shrinks it between `brk_base` and USER_MMAP_BASE; the value
    /// is byte-granular, the pages are mapped page-granular.
    pub brk: u64,
    /// User FS base (phase 3.2): where `arch_prctl(ARCH_SET_FS)` parked the
    /// thread pointer -- TLS.  Published to the MSR on every switch to the
    /// process; `fork` copies it, `execve` clears it (a fresh image installs
    /// its own).
    pub fs_base: u64,
    /// User GS base (phase 3.2): the value swapgs hands to ring 3
    /// (`arch_prctl` ARCH_SET_GS).  Lives in the shadow slot
    /// (IA32_KERNEL_GS_BASE) while the kernel runs; switched like fs_base.
    pub gs_base: u64,
    /// The pid a `Waiting` process waits for (0 = any child).
    wait_pid: u64,
    /// Priority level, 0 = best.
    pub prio: u8,
    /// Ticks left in the current time slice.
    slice_left: u32,
    /// Tick at which the process was born (field 22 of /proc/<pid>/stat).
    pub start_tick: u64,
    /// CPU ticks charged so far (only while running).
    pub used: u64,
    /// The user half of those ticks (phase 3.4): the ones the timer took
    /// while the process was in ring 3 -- rusage's ru_utime.
    pub user_used: u64,
    /// The system half (phase 3.4): ticks taken inside the kernel on the
    /// process's behalf (a syscall doing I/O) -- ru_stime.
    pub sys_used: u64,
    /// rusage of reaped children (phase 3.4): each wait4/wait adds the
    /// child's own pair plus what its children left it -- RUSAGE_CHILDREN.
    pub child_user: u64,
    pub child_sys: u64,
    /// Memory accounting (phase 6): resident pages this process has faulted
    /// in (anon zero-fill, swap-in, eager mappings), pages currently sitting
    /// in swap, and the fault counts /proc reports.  The sweeper
    /// (mem/reclaim.rs) charges evictions here; the OOM killer reads them.
    pub rss_pages: u64,
    pub swap_pages: u64,
    pub fault_min: u64,
    pub fault_maj: u64,
    /// Watchdog: CPU ticks the process may use in total.
    budget: u64,
    /// Clock time (ns, hw::clock) at which a sleeping process becomes ready
    /// again; 0 when it is not sleeping on a deadline (phase 3.5.1: this
    /// was a tick count, which made every sleep a multiple of 10 ms).
    wake_ns: u64,
    /// For lib/stall.rs: when the process was woken and has not run since, 0
    /// otherwise.
    woken_ns: u64,
    /// CPU time saved up by sleeping, spent by running.  A process that has
    /// some answers events (the X server, a window being used); one that has
    /// none computes, and leaves the CPU to the first kind.
    credit_ns: i64,
    /// Clock time at which the process left the CPU.
    off_ns: u64,
    /// It left the CPU to sleep or wait, not because it was preempted.
    off_slept: bool,
    /// For lib/stall.rs: the system call it is in (`stall::USER`: none).
    pub in_kernel: u64,
    /// ITIMER_REAL: tick at which SIGALRM is raised (0 = disarmed) and the
    /// reload interval in ticks (0 = one shot).  setitimer / alarm.
    pub itimer_next: u64,
    pub itimer_interval: u64,
    /// Times the process was given the CPU.
    pub switches: u64,
    /// Times the tick took the CPU away (slice used up or better process).
    pub preempts: u64,
    /// Order of death (1 = first to end since boot), 0 while alive.
    pub exit_seq: u64,
    /// Thread group id (phase 4.2): the pid of the group leader.  `pid` is
    /// the thread id (the table key); `tgid` is what getpid(), wait() and
    /// kill() speak.  Equal to `pid` for a plain process and for a leader.
    pub tgid: u64,
    /// CLONE_CHILD_CLEARTID / set_tid_address: a user address that gets 0
    /// stored in it, and its futex waiters woken, when this thread ends --
    /// the join primitive.  0 = none.
    pub clear_child_tid: u64,
    /// A leader that called thread_exit while workers live: parked until the
    /// last worker ends, then the process exits with status 0.
    pub leader_exited: bool,
}

/// `wait_pid` of a leader parked by thread_exit: no pid ever matches it, so
/// no child's death wakes the parked leader.
const PARKED_LEADER: u64 = u64::MAX - 1;

/// The saved context of the main context (the shell / boot flow): the other
/// side of every process <-> kernel switch.
static mut MAIN_SAVED: SavedCtx = SavedCtx::ZERO;

/// The process on the CPU, null while the kernel runs.
static mut CURRENT: *mut Process = core::ptr::null_mut();
/// Clock time at which it got the CPU.
static mut RUN_SINCE_NS: u64 = 0;
/// Somebody became ready while the kernel worked: look at the way out.
static RESCHED: AtomicBool = AtomicBool::new(false);

/// The process table, in pid order (pushed at spawn, drained by reap).
static mut TABLE: Vec<Box<Process>> = Vec::new();
static mut NEXT_PID: u64 = 1;
/// Death counter behind `Process::exit_seq`.
static mut EXIT_SEQ: u64 = 0;

/// The userland init (phase 3.3): pid 1 once the kernel handed over, 0
/// while the kernel shell is the session.  Orphans are re-parented to it
/// (it reaps them through `wait`, like every unix) and it is the one
/// process the boot hands a `NO_WATCHDOG` budget to.
static INIT_PID: AtomicU64 = AtomicU64::new(0);

/// Record the init pid (the boot hand-over, once).
pub fn set_init(pid: u64) {
    INIT_PID.store(pid, Ordering::Relaxed);
}

/// The live init, if one is running.
pub fn init_pid() -> Option<u64> {
    let pid = INIT_PID.load(Ordering::Relaxed);
    (pid != 0 && has_live(pid)).then_some(pid)
}

/// Next death number (interrupts masked at every call site).
fn next_exit_seq() -> u64 {
    // SAFETY: single CPU, callers run with IF=0.
    unsafe {
        EXIT_SEQ += 1;
        EXIT_SEQ
    }
}

/// Bring-up: nothing to do beyond the static initialisers (the table is
/// empty and PIDs restart at 1); the call site logs the phase line.
pub fn init() {}

// ---------------------------------------------------------------- accessors

/// The running process, or None while the kernel (shell) runs.
pub fn current() -> Option<&'static mut Process> {
    // SAFETY: CURRENT is null or a process owned by the table / the CPU.
    unsafe {
        let p = CURRENT;
        if p.is_null() {
            None
        } else {
            Some(&mut *p)
        }
    }
}

/// Thread id of the running thread (0 = the kernel itself): the table key,
/// what every kernel wait list (futex, sockets) identifies a parked caller
/// by.  For a plain process it is also its pid.
pub fn getpid() -> u64 {
    current().map_or(0, |p| p.pid)
}

/// Process id of the running thread's group (phase 4.2): what getpid(2),
/// wait(2), kill(2) and the process-group calls mean by "me".  Equal to
/// `getpid()` unless the caller is a worker thread.
pub fn tgid() -> u64 {
    current().map_or(0, |p| p.tgid)
}

/// The absolute, normalized form of `path` as the *calling process* sees
/// it: relative paths resolve against the process's own cwd (phase 3.1),
/// or the shell's when no process is running (kernel context).  This is
/// what every path-taking syscall uses; the shell's own commands keep
/// resolving against fsys::cwd().
pub fn abs_current(path: &str) -> String {
    let cwd = match current() {
        Some(p) if !p.cwd.is_empty() => p.cwd.clone(),
        _ => String::from(crate::fs::fsys::cwd()),
    };
    match current() {
        Some(p) if !p.root.is_empty() => crate::fs::vfs::normalize_in(&p.root, &cwd, path),
        _ => crate::fs::vfs::normalize(&cwd, path),
    }
}

/// The current process's `chroot` directory, None for the real root (the
/// VFS's hook: an absolute symlink target starts there).
pub fn current_root() -> Option<String> {
    current().and_then(|p| if p.root.is_empty() { None } else { Some(p.root.clone()) })
}

/// A path of the real tree as the current process names it: the `chroot`
/// prefix comes off.  None when the path lies outside its root.
pub fn visible_path(abs: &str) -> Option<String> {
    let Some(root) = current_root() else { return Some(String::from(abs)) };
    let rest = abs.strip_prefix(root.as_str())?;
    match rest.as_bytes().first() {
        None => Some(String::from("/")),
        Some(b'/') => Some(String::from(rest)),
        _ => None,
    }
}

/// Iterate over the table, main context only (shell commands: `ps`).
pub fn for_each<F: FnMut(&Process)>(mut f: F) {
    // SAFETY: read-only walk from the main context with no process running
    // (the run queue is drained before the shell gets control back).
    unsafe {
        for p in &*addr_of_mut!(TABLE) {
            f(p);
        }
    }
}

/// Process count still in the table (ready or zombie, before reaping).
pub fn count() -> usize {
    // SAFETY: as `for_each`.
    unsafe { (*addr_of_mut!(TABLE)).len() }
}

/// The flat NUL-separated form of an argv (phase 3.3, what
/// /proc/<pid>/cmdline serves): every argument followed by its NUL,
/// capped at 512 bytes -- the whole honest command line, or as much of
/// it as fits.
pub fn argv_flat(argv: &[Vec<u8>]) -> Vec<u8> {
    const CAP: usize = 512;
    let mut out = Vec::new();
    for a in argv {
        if out.len() >= CAP {
            break;
        }
        let n = a.len().min(CAP - out.len());
        out.extend_from_slice(&a[..n]);
        out.push(0);
    }
    out
}

// ------------------------------------------------------- procfs snapshot

/// What procfs needs to know about one process (phase 3.3).  A plain copy
/// taken under masked interrupts, so the formatting that follows cannot
/// race the tick's state flips or a concurrent spawn's table growth.
pub struct ProcInfo {
    pub pid: u64,
    pub ppid: u64,
    pub state: State,
    pub prio: u8,
    pub used: u64,
    /// The user / system halves of `used` (ticks, field 14/15 of stat).
    pub user_used: u64,
    pub sys_used: u64,
    /// Tick at which the process started (field 22 of stat).
    pub start_tick: u64,
    pub switches: u64,
    pub name: String,
    pub argv: Vec<u8>,
    pub exe: String,
    /// The working directory (phase 3.3.6, /proc/<pid>/cwd).
    pub cwd: String,
    /// Process group and session (phase 3.3.4), for /proc's stat / status.
    pub pgid: u64,
    pub sid: u64,
    /// Memory accounting (phase 6), for /proc's stat / status / meminfo:
    /// resident pages, pages sitting in swap, reserved lazy pages and the
    /// fault counts.
    pub rss_pages: u64,
    pub swap_pages: u64,
    pub vm_pages: u64,
    pub fault_min: u64,
    pub fault_maj: u64,
}

/// Snapshot the whole table (procfs's /proc/<pid>/ and the `ps` of a
/// userland session).  Read-only, interrupts masked for the walk.
pub fn snapshot_table() -> Vec<ProcInfo> {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: read-only walk with interrupts masked (no spawn / reap /
    // kill can interleave -- they need the CPU we hold).
    let out = unsafe {
        let table = &*addr_of_mut!(TABLE);
        table
            .iter()
            // Worker threads are not processes: /proc and `ps` list the
            // group once, under its leader (phase 4.2).
            .filter(|p| p.tgid == p.pid)
            .map(|p| ProcInfo {
                pid: p.pid,
                ppid: p.ppid,
                state: p.state,
                prio: p.prio,
                used: p.used,
                user_used: p.user_used,
                sys_used: p.sys_used,
                start_tick: p.start_tick,
                switches: p.switches,
                name: p.name.clone(),
                argv: p.argv.clone(),
                exe: p.exe.clone(),
                cwd: p.cwd.clone(),
                pgid: p.pgid,
                sid: p.sid,
                rss_pages: p.rss_pages,
                swap_pages: p.swap_pages,
                vm_pages: p.aspace.as_ref().map_or(0, |a| a.vm_reserved_pages()),
                fault_min: p.fault_min,
                fault_maj: p.fault_maj,
            })
            .collect()
    };
    // SAFETY: flags came from cli_save on this stack.
    unsafe { crate::arch::irq::restore(flags) };
    out
}

/// One region of /proc/<pid>/maps: a range, its permissions and an
/// optional label ([stack], [heap], the executable path).
pub struct MapRegion {
    pub start: u64,
    pub end: u64,
    pub read: bool,
    pub write: bool,
    pub exec: bool,
    pub shared: bool,
    pub label: String,
}

/// The memory map of `pid`, in ascending address order: the lazy VMA
/// reservations plus every present user leaf of its page tables, merged
/// into contiguous runs of the same permissions.  None when no such
/// process exists.
pub fn maps_of(pid: u64) -> Option<Vec<MapRegion>> {
    use crate::mem::vma::{Vma, VmaKind};
    use crate::mem::vmm::pte_flags;

    let flags = crate::arch::irq::save_disable();
    // SAFETY: read-only walk of the table and page tables with interrupts
    // masked (no spawn / reap / munmap can interleave on this CPU).
    let out = unsafe {
        let table = &*addr_of_mut!(TABLE);
        table.iter().find(|p| p.pid == pid && p.tgid == p.pid).map(|p| {
            let mut regions: Vec<MapRegion> = Vec::new();
            let Some(a) = p.aspace.as_ref() else { return regions };
            let vmas = a.vm_snapshot();
            let stack_bottom = crate::mem::vmm::USER_STACK_TOP - crate::user::elf::ELF_STACK_SIZE;
            let heap_end = (p.brk + crate::mem::vmm::PAGE - 1) / crate::mem::vmm::PAGE
                * crate::mem::vmm::PAGE;
            let label_of = |start: u64, end: u64| -> String {
                if start == stack_bottom && end == crate::mem::vmm::USER_STACK_TOP {
                    String::from("[stack]")
                } else if p.brk >= p.brk_base
                    && start >= p.brk_base
                    && end <= heap_end.max(p.brk_base)
                    && start < heap_end
                {
                    String::from("[heap]")
                } else if !p.exe.is_empty()
                    && p.brk_base > crate::mem::vmm::USER_CODE_BASE
                    && start >= crate::mem::vmm::USER_CODE_BASE
                    && end <= p.brk_base
                {
                    p.exe.clone()
                } else {
                    String::new()
                }
            };

            // Lazy reservations: the VMA knows the permissions even when
            // no page was ever touched.
            for v in &vmas {
                let (read, write, exec) = match v.kind {
                    VmaKind::None => (false, false, false),
                    VmaKind::Anon => (true, v.w, v.x),
                    VmaKind::Bus => (true, v.w, v.x),
                };
                regions.push(MapRegion {
                    start: v.start,
                    end: v.end,
                    read,
                    write,
                    exec,
                    shared: false,
                    label: label_of(v.start, v.end),
                });
            }

            // Present (and swapped) leaves outside any VMA: the eager
            // mappings (program image, file maps, trampoline, ...).
            let covered = |addr: u64| vmas.iter().any(|v: &Vma| addr >= v.start && addr < v.end);
            a.scan_user_leaves(|va, pte, _slot| {
                if pte & pte_flags::P != 0 && !covered(va) {
                    let write = pte & (pte_flags::RW | pte_flags::COW) != 0;
                    let exec = pte & pte_flags::NX == 0;
                    let shared = pte & pte_flags::SHARED != 0;
                    let end = va + crate::mem::vmm::PAGE;
                    let label = label_of(va, end);
                    if let Some(last) = regions.last_mut() {
                        if last.end == va
                            && last.write == write
                            && last.exec == exec
                            && last.shared == shared
                            && last.label == label
                        {
                            last.end = end;
                            return true;
                        }
                    }
                    regions.push(MapRegion {
                        start: va,
                        end,
                        read: true,
                        write,
                        exec,
                        shared,
                        label,
                    });
                }
                true
            });
            regions.sort_unstable_by_key(|r| r.start);
            regions
        })
    };
    // SAFETY: flags came from save_disable on this stack.
    unsafe { crate::arch::irq::restore(flags) };
    out
}

/// Number of live group leaders (the sweeper's scan estimate).
pub fn count_leaders() -> u64 {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: read-only walk with interrupts masked.
    let n = unsafe {
        let table = &*addr_of_mut!(TABLE);
        table.iter().filter(|p| p.tgid == p.pid && p.state != State::Zombie).count() as u64
    };
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
    n
}

/// The reclaim sweeper's walk (mem/reclaim.rs): `f` runs on every live
/// group leader (it charges accounting and tracks the eviction budget
/// itself).  Interrupts masked for the whole walk -- `f` must not enable
/// them, it writes page tables through the direct map.
pub fn reclaim_for_each_leader(mut f: impl FnMut(&mut Process)) {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: IRQ-masked single-CPU mutation of the table's entries; no
    // spawn / kill / reap can interleave (they need the CPU we hold).
    unsafe {
        let table = &mut *addr_of_mut!(TABLE);
        for p in table.iter_mut() {
            if p.tgid == p.pid && p.state != State::Zombie && p.aspace.is_some() {
                f(p);
            }
        }
    }
    // SAFETY: flags came from cli_save on this stack.
    unsafe { crate::arch::irq::restore(flags) };
}

/// The OOM killer's pick (mem/reclaim.rs): the live group leader with the
/// largest resident set.  `exclude_tgid`: the caller's whole thread group
/// (its members have a clean -ENOMEM answer, and killing a group another
/// of whose threads is running would tear down live page tables).
/// Never a kernel thread.  Returns (pid, rss).
pub fn oom_victim(exclude_tgid: u64) -> Option<(u64, u64)> {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: read-only walk with interrupts masked.
    let pick = unsafe {
        let table = &*addr_of_mut!(TABLE);
        table
            .iter()
            .filter(|p| {
                p.tgid == p.pid
                    && p.state != State::Zombie
                    && p.aspace.is_some()
                    && p.tgid != exclude_tgid
            })
            .max_by_key(|p| p.rss_pages)
            .filter(|p| p.rss_pages > 0)
            .map(|p| (p.pid, p.rss_pages))
    };
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
    pick
}

/// The live pids of process group `pgrp` (phase 3.3.4): what a ^C through
/// a terminal's foreground claim and a `kill(-pgrp)` reach.
pub fn group_pids(pgrp: u64) -> Vec<u64> {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: read-only walk with interrupts masked.
    let out = unsafe {
        let table = &*addr_of_mut!(TABLE);
        table
            .iter()
            // One entry per process: a signal aimed at the group reaches
            // each process once, not once per thread (phase 4.2).
            .filter(|p| p.pgid == pgrp && p.state != State::Zombie && p.tgid == p.pid)
            .map(|p| p.pid)
            .collect()
    };
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
    out
}

/// Every live pid except `me` and init (the `kill(-1)` ladder: pid 1 is
/// the session itself, it never takes part in a broadcast).
pub fn all_pids_but(me: u64) -> Vec<u64> {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: read-only walk with interrupts masked.
    let out = unsafe {
        let table = &*addr_of_mut!(TABLE);
        table
            .iter()
            .filter(|p| p.tgid != me && p.pid != 1 && p.state != State::Zombie && p.tgid == p.pid)
            .map(|p| p.pid)
            .collect()
    };
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
    out
}

// ------------------------------------------------------------------ spawn

/// Create a process, ready to be scheduled.  `timeout_ticks` is the
/// watchdog budget (0 = default 3 s); `ppid` is the parent (0 = the
/// kernel / shell itself).  `cwd` is the starting working directory,
/// `brk_base` / `brk` the heap bounds (0 = none, kernel threads; a fresh
/// image starts with both on the page after its last segment).
fn spawn_common(
    name: String,
    aspace: Option<AddressSpace>,
    entry: Entry,
    start: (u64, u64),
    timeout_ticks: u64,
    prio: u8,
    ppid: u64,
    cwd: String,
    brk_base: u64,
    brk: u64,
) -> Result<u64, &'static str> {
    if prio >= PRIO_LEVELS {
        return Err("bad priority");
    }
    // The tick walks the table to wake sleepers, and the shell calls us with
    // interrupts on: growing the table (which may reallocate) must not be
    // interrupted, so the guard covers the whole spawn.
    let _g = crate::arch::irq::IrqGuard::new();
    // Process limit (zombies count: they still hold a kernel stack), and the
    // table slot reserved up front so the push below cannot abort the kernel
    // on an exhausted heap.
    // SAFETY: interrupts masked by the guard, single CPU.
    unsafe {
        let table = &mut *addr_of_mut!(TABLE);
        if table.len() >= MAX_PROCS {
            return Err("too many processes");
        }
        if table.try_reserve(1).is_err() {
            return Err("out of memory (process table)");
        }
    }
    let layout = Layout::from_size_align(KSTACK_SIZE, 4096).map_err(|_| "bad layout")?;
    // SAFETY: valid non-zero layout.
    let kstack = unsafe { alloc_zeroed(layout) };
    if kstack.is_null() {
        return Err("out of memory (kernel stack)");
    }
    let ktop = kstack as u64 + KSTACK_SIZE as u64;

    // The first switch lands on the architecture's trampoline, which calls
    // `proc_start`, with interrupts masked until ring 3.
    // SAFETY: the stack was just allocated; planting its first frame is ours.
    let saved = unsafe { SavedCtx::new_on_stack(ktop) };

    let proc = Process {
        pid: 0, // assigned below, under the interrupt guard
        ppid,
        name,
        state: State::Ready,
        outcome: Outcome::None,
        aspace,
        kstack,
        kstack_top: ktop,
        saved,
        entry: Some(entry),
        start,
        fpu: FpuState::new(),
        signals: SignalState::new(),
        fds: FdTable::with_stdio(),
        cwd,
        root: String::new(),
        nice: 0,
        argv: Vec::new(),
        exe: String::new(),
        abi: crate::user::abi::Abi::Prism,
        umask: 0o022,
        rlim: crate::user::rlimit_core::RlimitTable::new(
            crate::user::usermode::USER_STACK_SIZE,
            crate::user::fd::MAX_FDS as u64,
        ),
        cred: crate::fs::vfs::Cred::ROOT,
        suid: 0,
        sgid: 0,
        pgid: 0, // assigned with the pid below: a fresh process leads its own
        sid: 0,
        ctty: 0,
        brk_base: brk_base,
        brk,
        fs_base: 0,
        gs_base: 0,
        wait_pid: 0,
        prio,
        slice_left: SLICE_TICKS,
        start_tick: crate::hw::tick::ticks(),
        used: 0,
        user_used: 0,
        sys_used: 0,
        child_user: 0,
        child_sys: 0,
        rss_pages: 0,
        swap_pages: 0,
        fault_min: 0,
        fault_maj: 0,
        budget: if timeout_ticks == 0 { DEFAULT_TIMEOUT_TICKS } else { timeout_ticks },
        wake_ns: 0,
        woken_ns: 0,
        credit_ns: CREDIT_NEW_NS,
        off_ns: crate::arch::clock::now_ns(),
        off_slept: false,
        in_kernel: stall::USER,
        itimer_next: 0,
        itimer_interval: 0,
        switches: 0,
        preempts: 0,
        exit_seq: 0,
        tgid: 0, // assigned with the pid below: a fresh process leads its own group
        clear_child_tid: 0,
        leader_exited: false,
    };
    // SAFETY: interrupts masked by the guard taken above, single CPU.
    unsafe {
        // Fallible Box::new: a null from the heap is an error for the caller
        // (-ENOMEM / -EAGAIN), not a panic = abort of the whole machine.
        let blayout = Layout::new::<Process>();
        let raw = alloc_raw(blayout) as *mut Process;
        if raw.is_null() {
            dealloc(kstack, layout);
            return Err("out of memory (process control block)");
        }
        raw.write(proc);
        let pid = NEXT_PID;
        NEXT_PID += 1;
        let mut b = Box::from_raw(raw);
        b.pid = pid;
        // A fresh process is a group of one and a session of one (the
        // kernel-spawned init included); `setsid` and `setpgid` from ring 3
        // rearrange the tree later.
        b.pgid = pid;
        b.sid = pid;
        b.tgid = pid;
        (*addr_of_mut!(TABLE)).push(b);
        Ok(pid)
    }
}

/// Spawn a user program from its flat image (built-in test programs) at the
/// default priority.
pub fn spawn_user(prog: &Prog) -> Result<u64, &'static str> {
    spawn_user_prio(prog, PRIO_DEFAULT)
}

/// Spawn a user program at priority `prio` (0 = best).
pub fn spawn_user_prio(prog: &Prog, prio: u8) -> Result<u64, &'static str> {
    // On a late failure the address space is dropped here with the locals
    // (RAII: its Drop frees the user half through the direct map).
    let aspace = usermode::build_aspace(prog.image())?;
    let start = (vmm::USER_CODE_BASE, vmm::USER_STACK_TOP);
    // The flat image is read-only code; the break starts on the page after
    // it, where `brk` can map heap pages (phase 3.1).
    let brk = vmm::USER_CODE_BASE + (prog.image().len() as u64).div_ceil(vmm::PAGE) * vmm::PAGE;
    let cwd = String::from(crate::fs::fsys::cwd());
    spawn_common(String::from(prog.name), Some(aspace), Entry::User, start, prog.timeout, prio, 0, cwd, brk, brk)
}

/// Spawn a process from a loaded ELF image (phase 2.4).  The break starts
/// right after the last segment (phase 3.1), the cwd is the shell's.
/// `timeout_ticks` is the watchdog CPU budget (0 = the 3 s default): the
/// shell's `exec -t` (phase 3.3) raises it for the long-running programs
/// -- the user-space cube turns its wheels for hours on a screen's worth
/// of per-frame rendering.
pub fn spawn_loaded(name: String, prog: Loaded, prio: u8, timeout_ticks: u64) -> Result<u64, &'static str> {
    let brk = prog.image_end;
    let cwd = String::from(crate::fs::fsys::cwd());
    // The image's ABI is the process's (user/abi.rs): a Linux ELF loaded by
    // the Linux layer's loader speaks Linux's numbers from its first system
    // call on, a PrismOS one PrismOS's own.
    let abi = prog.abi;
    let spawned = spawn_common(name, Some(prog.aspace), Entry::User, (prog.entry, prog.rsp), timeout_ticks, prio, 0, cwd, brk, brk);
    if let Ok(pid) = spawned {
        // Single CPU: the child cannot run before the caller yields, so the
        // fixup lands before its first switch -- the same pattern fork uses.
        let _ = with_pid_mut(pid, |c| {
            c.abi = abi;
            // A Linux image also moves its cwd inside the Linux system's
            // root (linux/fs/path.rs): what the process calls "/" is
            // /usr/linux, and its relative paths must resolve there.
            if abi == crate::user::abi::Abi::Linux {
                c.cwd = crate::linux::fs::path::clamp_cwd(&c.cwd);
            }
        });
    }
    spawned
}

/// Spawn a kernel thread (runs `f` in ring 0 on its own kernel stack).
/// Kernel threads have no watchdog and are never preempted: they must
/// cooperate on their own.
pub fn spawn_kernel(name: &'static str, f: fn()) -> Result<u64, &'static str> {
    spawn_common(
        String::from(name),
        None,
        Entry::Kernel(f),
        (0, 0),
        0,
        PRIO_DEFAULT,
        0,
        String::from("/"),
        0,
        0,
    )
}

/// Run `f` on the process with the given pid, if it is in the table.
/// Interrupts are masked for the walk (the tick shares the table).
pub fn with_pid_mut<R>(pid: u64, f: impl FnOnce(&mut Process) -> R) -> Option<R> {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: interrupts masked; the callback must not switch away.
    let r = unsafe {
        let table = &mut *addr_of_mut!(TABLE);
        let mut r = None;
        for p in table.iter_mut() {
            if p.pid == pid {
                r = Some(f(p));
                break;
            }
        }
        r
    };
    // SAFETY: flags came from cli_save on this stack.
    unsafe { crate::arch::irq::restore(flags) };
    r
}

// ---------------------------------------------------------- fork (phase 2.5)

/// `fork()` (syscall 8): duplicate the calling process.  The address space
/// is cloned copy-on-write (mem/vmm.rs): no data page is copied up front,
/// every writable page is turned read-only + COW in both spaces and the
/// first writer pays for the copy.  The child is a Ready process entered
/// through its own trampoline with the parent's register frame (rax = 0:
/// the child's fork returns 0, the parent's returns the child's pid).  The
/// child keeps the name, priority, signal handlers and the descriptor
/// table (the descriptions themselves are shared: same file offsets, same
/// pipe ends -- POSIX); it gets a fresh watchdog budget, a copy of the
/// parent's x87 / SSE state and empty pending / blocked signal masks.
/// Returns the child's pid or -ENOMEM.
pub fn fork_current(frame: &TrapFrame) -> i64 {
    let Some(cur) = current() else { return -EFAULT };
    if cur.aspace.is_none() {
        return -EFAULT; // a kernel thread cannot fork
    }
    // Process limit (RLIMIT_NPROC): refuse before paying for the COW clone.
    // Zombies count, they keep a kernel stack until their parent waits.
    // SAFETY: syscall context, read-only length probe of the table.
    if unsafe { (*addr_of_mut!(TABLE)).len() } >= MAX_PROCS {
        return -EAGAIN;
    }
    // Rough pre-check: the COW clone needs its own page-table tree (PML4
    // plus one table per 2 MiB of image).  The walk also fails per page
    // under pressure, which self-heals (no child, parent COW bits clear
    // themselves on the next write).
    {
        let free = crate::mem::pmm::stats_snapshot().free_pages.load(Ordering::Relaxed);
        if free < 64 {
            return -ENOMEM;
        }
    }
    // Capture the live FPU state first: the registers still hold what the
    // parent's user code last executed.
    // SAFETY: the FPU is enabled for user processes (usermode::init), and
    // the kernel itself is soft-float.
    unsafe { cur.fpu.save() };

    // The parent is the caller's *process* (phase 4.2): a fork from a worker
    // thread makes a child of the whole group, whose wait() any thread may do.
    let (name, prio, pid_of_parent) = (cur.name.clone(), cur.prio, cur.tgid);
    let fpu = cur.fpu.snapshot();
    let signals = cur.signals.fork_copy();
    // The child keeps the caller's command line, binary path and umask
    // (phase 3.3): /proc must show what the process tree is.
    let (argv, exe, umask) = (cur.argv.clone(), cur.exe.clone(), cur.umask);
    let rlim = cur.rlim;
    let (cred, suid, sgid) = (cur.cred, cur.suid, cur.sgid);
    // And its session / process group / controlling terminal (phase 3.3.4):
    // a forked child joins nothing, it is born where the parent is.
    let (pgid, sid, ctty) = (cur.pgid, cur.sid, cur.ctty);
    // The child shares the parent's open descriptions (Rc bumps): the
    // tables are separate, what they point at is not.
    let fds = cur.fds.fork_copy();
    // The child speaks the parent's ABI: it returns into the same image,
    // whose loader decided which syscall world it lives in.
    let abi = cur.abi;
    // The child keeps the parent's working directory and program break
    // (phase 3.1: the COW clone copies the heap pages, so the break value
    // carries over as is) -- and its TLS pointers (phase 3.2: the child
    // returns to ring 3 with the parent's FS / GS base; POSIX keeps the
    // alternate stack / thread pointer state across fork).
    let (root, nice) = (cur.root.clone(), cur.nice);
    let (cwd, brk_base, brk) = (cur.cwd.clone(), cur.brk_base, cur.brk);
    let (fs_base, gs_base) = (cur.fs_base, cur.gs_base);
    let parent_cr3 = cur.aspace.as_ref().map_or(0, |a| a.cr3());
    // Phase 6: the COW clone only duplicates *present* pages, so nothing may
    // sit in swap when it runs.  Read every swapped-out page back first
    // (rare: reclaim only evicts under pressure) and charge the parent's
    // accounting for what came home; the child then inherits the RSS.
    let parent_rss = {
        let Some(a) = cur.aspace.as_mut() else { return -EFAULT };
        let Some(n) = a.unswap_all() else { return -ENOMEM };
        let base = cur.rss_pages + n;
        cur.rss_pages += n;
        cur.swap_pages = cur.swap_pages.saturating_sub(n);
        base
    };
    let aspace = {
        let Some(a) = cur.aspace.as_mut() else { return -EFAULT };
        match a.fork_cow() {
            Some(c) => c,
            None => return -ENOMEM,
        }
    };
    let child_cr3 = aspace.cr3();
    // The child resumes as if fork() had just returned 0.
    let mut child_frame = *frame;
    child_frame.set_ret(0);
    child_frame.resume_flags(); // IF on, TF off
    match spawn_common(
        name,
        Some(aspace),
        Entry::UserFrame(child_frame),
        (0, 0),
        NO_WATCHDOG, // phase 3.3: a userland child is nobody to contain
        prio,
        pid_of_parent,
        cwd,
        brk_base,
        brk,
    ) {
        Ok(pid) => {
            // SysV shared memory: the child holds the parent's attachments too.
            crate::user::shm::on_fork(parent_cr3, child_cr3);
            // Single CPU: the child cannot run before we yield, so the fixup
            // below happens-before its first switch.  The stdio table the
            // spawn built is dropped here, replaced by the parent's copy.
            let _ = with_pid_mut(pid, |c| {
                c.fpu = fpu;
                c.signals = signals;
                c.fds = fds;
                c.fs_base = fs_base;
                c.gs_base = gs_base;
                c.argv = argv;
                c.exe = exe;
                c.abi = abi;
                c.umask = umask;
                c.root = root;
                c.nice = nice;
                c.rlim = rlim;
                c.cred = cred;
                c.suid = suid;
                c.sgid = sgid;
                c.pgid = pgid;
                c.sid = sid;
                c.ctty = ctty;
                c.rss_pages = parent_rss; // the COW clone shares every page
                c.fault_min = 0;
                c.fault_maj = 0;
            });
            pid as i64
        }
        Err("too many processes") => -EAGAIN,
        Err(_) => -ENOMEM,
    }
}

// ---------------------------------------------------------- wait (phase 2.5)

/// The wait() status word for an outcome (the Linux encoding): exit status
/// in bits 8..15, the killing signal in bits 0..6.
pub fn wait_status(o: Outcome) -> u16 {
    match o {
        Outcome::Exited(c) => (((c & 0xff) << 8) & 0xff00) as u16,
        Outcome::Fault { vector, .. } => {
            let sig = match vector {
                0 | 16 | 19 => 8,  // #DE / x87 / SIMD -> SIGFPE
                6 => 4,             // #UD -> SIGILL
                1 | 3 => 5,         // #DB / #BP -> SIGTRAP
                12 | 17 => 7,       // #SS / #AC -> SIGBUS
                _ => 11,            // the rest is memory-ish -> SIGSEGV
            };
            sig as u16
        }
        Outcome::Timeout | Outcome::Killed => 9, // SIGKILL
        Outcome::Signaled(s) => (s & 0x7f) as u16,
        Outcome::None => 0,
    }
}

/// Read the outcome of `pid` from the table.
fn outcome_of(pid: u64) -> Outcome {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: read-only walk with interrupts masked.
    let o = unsafe {
        let table = &*addr_of_mut!(TABLE);
        let mut o = Outcome::None;
        for p in table.iter() {
            if p.pid == pid {
                o = p.outcome;
                break;
            }
        }
        o
    };
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
    o
}

/// Free the kernel stack of a process taken out of the table, then drop the
/// PCB.  The address space is already gone (zombify took it).
fn drop_reaped(p: Box<Process>) {
    if p.tgid == p.pid {
        crate::user::ptimer::drop_all(p.tgid);
    }
    // SAFETY: the layout is the one the stack was allocated with; nobody
    // can be running on it (it left the table, the CPU is elsewhere).
    unsafe {
        dealloc(p.kstack, Layout::from_size_align(KSTACK_SIZE, 4096).unwrap());
    }
    drop(p);
}

/// Park until a child matching `want` (0 = any) dies; zombify flips us back
/// to Ready and the scheduler (main loop or a peer) switches to us.
fn park_for_child(want: u64) {
    // SAFETY: syscall context, IF=0, we are CURRENT.
    unsafe {
        let cur = CURRENT;
        (*cur).wait_pid = want;
        (*cur).state = State::Waiting;
        match pick_ready((*cur).pid, u8::MAX) {
            Some(next) => {
                cpu_state_for(next);
                switch_ctx(&mut (*cur).saved, &(*next).saved);
            }
            None => switch_to_main(&mut (*cur).saved),
        }
        (*CURRENT).state = State::Running;
    }
}

/// `waitid(idtype, id, siginfo, options)` (syscall 157): P_ALL 0, P_PID 1,
/// P_PGID 2; WNOHANG 1, WEXITED 4, WNOWAIT 0x01000000.  Nothing stops or
/// continues here, so WSTOPPED (2) / WCONTINUED (8) alone find no event.
/// With WNOHANG and no dead child: 0, and si_signo / si_pid are 0.
pub fn sys_waitid(idtype: u64, id: u64, info_p: u64, options: u64) -> i64 {
    const WEXITED: u64 = 4;
    const WNOWAIT: u64 = 0x0100_0000;
    if options & !(WNOHANG | 2 | WEXITED | 8 | WNOWAIT) != 0 || options & (2 | WEXITED | 8) == 0 || idtype > 2 {
        return -EINVAL;
    }
    let Some(cur) = current() else { return -EFAULT };
    let (me, my_pgid) = (cur.tgid, cur.pgid);
    let pgid = if id == 0 { my_pgid } else { id };
    let mut si = [0u8; 128];
    loop {
        let (mut hit, mut have_kids) = (None, false);
        // SAFETY: syscall context, IF=0; read-only walk.
        unsafe {
            for q in (*addr_of_mut!(TABLE)).iter() {
                let named = match idtype {
                    0 => true,
                    1 => q.pid == id,
                    _ => q.pgid == pgid,
                };
                if q.ppid != me || q.tgid != q.pid || !named {
                    continue;
                }
                have_kids = true;
                if options & WEXITED != 0 && q.state == State::Zombie {
                    hit = Some((q.pid, q.cred.uid, wait_status(q.outcome)));
                    break;
                }
            }
        }
        if let Some((pid, uid, st)) = hit {
            let (code, status) = if st & 0x7f == 0 { (1i32, (st >> 8) as i32) } else { (2, (st & 0x7f) as i32) };
            si[0..4].copy_from_slice(&(signal::SIGCHLD as i32).to_le_bytes());
            si[8..12].copy_from_slice(&code.to_le_bytes()); // CLD_EXITED / CLD_KILLED
            si[16..20].copy_from_slice(&(pid as u32).to_le_bytes());
            si[20..24].copy_from_slice(&uid.to_le_bytes());
            si[24..28].copy_from_slice(&status.to_le_bytes());
            if info_p != 0 && !crate::user::fd::copy_out(info_p, 0, &si) {
                return -EFAULT;
            }
            if options & WNOWAIT == 0 {
                let r = wait_current(pid, 0, WNOHANG, 0);
                if r < 0 {
                    return r;
                }
            }
            return 0;
        }
        if !have_kids {
            return -ECHILD;
        }
        if options & WNOHANG != 0 {
            if info_p != 0 && !crate::user::fd::copy_out(info_p, 0, &si) {
                return -EFAULT;
            }
            return 0;
        }
        park_for_child(if idtype == 1 { id } else { 0 });
    }
}

/// `wait(pid, status_ptr, flags)` (syscall 9) and `wait4(pid, status_ptr,
/// flags, rusage_ptr)` (syscall 66, phase 3.4): reap a child.  `pid` is a
/// child pid, or 0 / (u64)-1 for "any child"; `flags` & 1 is WNOHANG.
/// Blocks (State::Waiting, woken by the child's death) when children exist
/// but none has died yet.  Returns the reaped pid, 0 for WNOHANG with a
/// living child, -ECHILD with no matching child, -EFAULT for an unwritable
/// status word.  A non-zero `rusage_ptr` (wait4) receives the child's
/// ru_utime / ru_stime -- its own CPU plus everything its own children
/// left it -- and the caller's RUSAGE_CHILDREN grows by the same pair,
/// the way getrusage reports it.
/// Temporary: trace the exit/wait handshake (busybox init respawn hunt).
const TRACE_INIT: bool = false;

pub fn wait_current(pid_arg: u64, status_ptr: u64, flags: u64, rusage_ptr: u64) -> i64 {
    let Some(cur0) = current() else { return -EFAULT };
    // Children belong to the process, not to the thread that forked them.
    let me = cur0.tgid;
    drop(cur0);
    let want = if pid_arg == 0 || pid_arg == u64::MAX { 0 } else { pid_arg };
    let wnohang = flags & WNOHANG != 0;
    loop {
        // One matching zombie child, if any, and whether children exist.
        // SAFETY: syscall context, IF=0; read-only walk.
        let (zpid, have_kids) = unsafe {
            let table = &*addr_of_mut!(TABLE);
            let mut zpid = None;
            let mut have_kids = false;
            for q in table.iter() {
                // A worker thread of a child carries the child's ppid but is
                // not a child itself (phase 4.2).
                if q.ppid != me || q.tgid != q.pid {
                    continue;
                }
                if want != 0 && q.pid != want {
                    continue;
                }
                have_kids = true;
                if q.state == State::Zombie {
                    zpid = Some(q.pid);
                    break;
                }
            }
            (zpid, have_kids)
        };
        let Some(zpid) = zpid else {
            if !have_kids {
                return -ECHILD;
            }
            if wnohang {
                return 0;
            }
            if TRACE_INIT {
                crate::kprintln!("[trace] wait: pid={} parks for {}", me, want);
            }
            park_for_child(want);
            continue; // re-scan with the fresh table
        };

        // Write the status word first: on a bad pointer the child stays
        // reapable and the caller gets -EFAULT (Linux keeps it too).
        if status_ptr != 0 {
            let Some(cur) = current() else { return -EFAULT };
            let Some(aspace) = cur.aspace.as_ref() else { return -EFAULT };
            // The word may sit on a page the fork turned copy-on-write:
            // resolve it so the plain write below succeeds.
            if !aspace.ensure_writable(status_ptr) {
                return -EFAULT;
            }
            let st = wait_status(outcome_of(zpid)) as u32;
            if !aspace.write(status_ptr, &st.to_le_bytes(), false) {
                return -EFAULT;
            }
        }
        // Take it out and free its kernel stack.
        // SAFETY: the zombie is not on the CPU; removal under IF=0.
        let mut removed: Option<Box<Process>> = None;
        unsafe {
            let table = &mut *addr_of_mut!(TABLE);
            let mut i = 0;
            while i < table.len() {
                if table[i].pid == zpid {
                    removed = Some(table.remove(i));
                    break;
                }
                i += 1;
            }
        }
        if let Some(p) = removed {
            // The rusage the child leaves behind (phase 3.4): its own pair
            // plus its reaped children's -- what wait4 reports and what the
            // parent's RUSAGE_CHILDREN accumulates, the POSIX shape.  The
            // switch counters go with it (taken before the reap frees it).
            let (cu, cs, csw, civ) = (
                p.user_used.wrapping_add(p.child_user),
                p.sys_used.wrapping_add(p.child_sys),
                p.switches,
                p.preempts,
            );
            if TRACE_INIT {
                crate::kprintln!("[trace] wait: pid={} reaped {}", me, zpid);
            }
            drop_reaped(p);
            // SAFETY: syscall context, IF=0, we are CURRENT.
            unsafe {
                let cur = CURRENT;
                (*cur).child_user += cu;
                (*cur).child_sys += cs;
            }
            if rusage_ptr != 0 {
                let Some(cur) = current() else { return -EFAULT };
                let Some(aspace) = cur.aspace.as_ref() else { return -EFAULT };
                if !aspace.ensure_writable(rusage_ptr) {
                    return -EFAULT;
                }
                let ru = rusage_bytes(cu, cs, csw, civ);
                if !aspace.write(rusage_ptr, &ru, false) {
                    return -EFAULT;
                }
            }
        }
        return zpid as i64;
    }
}

// ------------------------------------------------------------- rusage

/// One tick is 10 ms (tick::HZ = 100): a tick count becomes the timeval
/// pair rusage reports.
fn ticks_to_timeval(ticks: u64) -> (u64, u64) {
    (ticks / 100, (ticks % 100) * 10_000)
}

/// The Linux x86-64 `struct rusage` (144 bytes): ru_utime / ru_stime as
/// two struct timeval, then fourteen `long` counters -- ru_maxrss and the
/// twelve the kernel has no story for yet (zero), plus ru_nvcsw /
/// ru_nivcsw which the PCB's own switches / preempts answer honestly.
fn rusage_bytes(user: u64, sys: u64, vcsw: u64, ivcsw: u64) -> Vec<u8> {
    let (ut, uu) = ticks_to_timeval(user);
    let (st, su) = ticks_to_timeval(sys);
    let mut w: Vec<u8> = Vec::new();
    let mut push = |v: u64| w.extend_from_slice(&v.to_le_bytes());
    push(ut);        // ru_utime.tv_sec
    push(uu);        // ru_utime.tv_usec
    push(st);        // ru_stime.tv_sec
    push(su);        // ru_stime.tv_usec
    push(0);         // ru_maxrss (no RSS accounting yet)
    push(0);         // ru_ixrss
    push(0);         // ru_idrss
    push(0);         // ru_isrss
    push(0);         // ru_minflt
    push(0);         // ru_majflt
    push(0);         // ru_nswap
    push(0);         // ru_inblock
    push(0);         // ru_oublock
    push(0);         // ru_msgsnd
    push(0);         // ru_msgrcv
    push(0);         // ru_nsignals
    push(vcsw);      // ru_nvcsw -- times the process was given the CPU
    push(ivcsw);     // ru_nivcsw -- times the tick took it away
    debug_assert_eq!(w.len(), 144);
    w
}

/// `getrusage(who, &rusage)` (syscall 67, phase 3.4): RUSAGE_SELF (0) is
/// the caller's own pair, RUSAGE_CHILDREN (-1) what its reaped children
/// accumulated; RUSAGE_THREAD (1) is SELF -- one process, one thread.
/// Anything else is -EINVAL.
pub fn sys_getrusage(who: u64, buf: u64) -> i64 {
    const RUSAGE_SELF: i64 = 0;
    const RUSAGE_CHILDREN: i64 = -1;
    const RUSAGE_THREAD: i64 = 1;
    let (user, sys, vcsw, ivcsw) = {
        let Some(cur) = current() else { return -EFAULT };
        match who as i64 {
            RUSAGE_SELF | RUSAGE_THREAD => (cur.user_used, cur.sys_used, cur.switches, cur.preempts),
            RUSAGE_CHILDREN => (cur.child_user, cur.child_sys, 0, 0),
            _ => return -EINVAL,
        }
    };
    let ru = rusage_bytes(user, sys, vcsw, ivcsw);
    let Some(cur) = current() else { return -EFAULT };
    let Some(aspace) = cur.aspace.as_ref() else { return -EFAULT };
    if !aspace.ensure_writable(buf) || !aspace.write(buf, &ru, false) {
        return -EFAULT;
    }
    0
}

// ----------------------------------------------------------- context switch

/// Rust side of the trampoline, running on the fresh kernel stack.
/// Never returns: a user process dives into ring 3 through `iretq_to_user`,
/// a kernel thread ends in `exit_current`.
pub(crate) extern "C" fn proc_start() -> ! {
    // SAFETY: CURRENT points at us, set by the switcher before the switch.
    let entry = unsafe { (*CURRENT).entry.take() };
    match entry {
        Some(Entry::User) => {
            // SAFETY: CURRENT points at us (set by the switcher).
            let (rip, rsp) = unsafe { (*CURRENT).start };
            let mut frame = usermode::user_frame(rip, rsp);
            // SAFETY: fully initialised ring 3 frame; interrupts masked, so
            // no window between the (kernel) GS hand-off and iretq.
            unsafe { usermode::iretq_to_user(&mut frame) }
        }
        Some(Entry::UserFrame(mut f)) => {
            // A fork child (phase 2.5): the parent's syscall frame, rax = 0.
            // It was sanitised at fork time; the ring 3 selectors are kept
            // as a belt-and-braces invariant.
            f.ensure_user_mode();
            // SAFETY: the frame holds a full ring 3 context, interrupts
            // masked until iretq turns them back on in ring 3.
            unsafe { usermode::iretq_to_user(&mut f) }
        }
        Some(Entry::Kernel(f)) => {
            f();
            exit_current(Outcome::Exited(0))
        }
        None => exit_current(Outcome::Exited(0)), // defensive: re-entry of a dead process
    }
}

/// `p` leaves the CPU: charge what it ran.
///
/// # Safety
/// Interrupts masked, `p` is the running process.
unsafe fn account_off(p: &mut Process) {
    let now = crate::arch::clock::now_ns();
    p.credit_ns = (p.credit_ns - now.saturating_sub(RUN_SINCE_NS) as i64).max(0);
    p.off_ns = now;
    p.off_slept = matches!(p.state, State::Sleeping | State::Waiting);
}

/// Scheduling rank inside a priority level: 0 goes before 1.
fn rank(p: &Process, now: u64) -> u8 {
    let off = now.saturating_sub(p.off_ns);
    let credit = if p.off_slept { p.credit_ns + off as i64 } else { p.credit_ns };
    // A millisecond at least, or a process that naps between two bursts of
    // work would pass for an interactive one at each wake-up.
    (credit < 1_000_000 && (p.off_slept || off < STARVED_NS)) as u8
}

/// Publish the CPU-side state for `next` *before* switching to it.  Safe
/// under any of our CR3s: the kernel half (code, boot stack, heap, direct
/// map) is shared by every address space.
///
/// # Safety
/// Interrupts must be masked; `next` must be owned by the table.
unsafe fn cpu_state_for(next: *mut Process) {
    // The FPU registers still hold the outgoing process's state (the kernel
    // itself is soft-float and never disturbs them).
    if !CURRENT.is_null() {
        stall::end((*CURRENT).in_kernel);
        account_off(&mut *CURRENT);
        (*CURRENT).fpu.save();
    }
    let p = &mut *next;
    CURRENT = next;
    let now = crate::arch::clock::now_ns();
    if p.off_slept {
        p.credit_ns = (p.credit_ns + now.saturating_sub(p.off_ns) as i64).min(CREDIT_MAX_NS);
        p.off_slept = false;
    }
    RUN_SINCE_NS = now;
    p.state = State::Running;
    if stall::on() {
        let woken = core::mem::take(&mut p.woken_ns);
        if woken != 0 {
            stall::add(stall::WAIT, crate::arch::clock::now_ns().saturating_sub(woken));
        }
        if p.in_kernel != stall::USER {
            stall::begin();
        }
    }
    p.slice_left = SLICE_TICKS;
    p.switches += 1;
    match &p.aspace {
        Some(a) => a.activate(),
        None => vmm::activate_kernel(),
    }
    usermode::set_kstack_top(p.kstack_top);
    // The user thread registers (phase 3.2): the FS base (TLS) straight,
    // the user GS base through the swapgs shadow slot.
    usermode::set_user_thread(p.fs_base, p.gs_base);
    p.fpu.restore();
}

/// Switch from the running process to the main (kernel/shell) context.
/// CPU state first, then the stack.  Control returns into `run_until_idle`.
///
/// # Safety
/// Interrupts masked; called from the process being suspended.
unsafe fn switch_to_main(cur: *mut SavedCtx) {
    if !CURRENT.is_null() {
        stall::end((*CURRENT).in_kernel);
        account_off(&mut *CURRENT);
        (*CURRENT).fpu.save();
    }
    CURRENT = core::ptr::null_mut();
    vmm::activate_kernel();
    usermode::set_kstack_top(0);
    // Kernel context: no user TLS in the thread registers (phase 3.2).
    usermode::set_user_thread(0, 0);
    switch_ctx(cur, addr_of_mut!(MAIN_SAVED));
}

/// Give up the CPU to a ready process of the same priority level or a better
/// one (round-robin in table order inside a level).  When nobody qualifies
/// the call returns at once: the caller keeps the CPU.  Returns, in the
/// switching case, once somebody switched back to us (the `yield` syscall
/// path).
pub fn yield_current() {
    // SAFETY: the running process exists; interrupts are masked (syscall
    // entry clears IF via SFMASK).
    unsafe {
        let cur = CURRENT;
        if cur.is_null() {
            return; // the kernel context never yields to itself
        }
        if let Some(next) = pick_ready((*cur).pid, (*cur).prio) {
            (*cur).state = State::Ready;
            cpu_state_for(next);
            switch_ctx(&mut (*cur).saved, &(*next).saved);
            // Back in our own context: the switcher republished the CPU
            // state (CURRENT, CR3, RSP0) for us before the switch.
            (*CURRENT).state = State::Running;
        }
    }
}

/// The ready process to run next, or None.  Candidates are ready processes
/// other than `after` whose level is `limit` or better (numerically <=);
/// the best level wins, inside a level the processes with credit go first
/// (`rank`), and among those the first one in table order after
/// `after` (round-robin; `after` = 0 means "from the start of the table").
fn pick_ready(after: u64, limit: u8) -> Option<*mut Process> {
    pick_ranked(after, (limit, u8::MAX))
}

/// `pick_ready` with a bound on the (level, rank) pair.
fn pick_ranked(after: u64, limit: (u8, u8)) -> Option<*mut Process> {
    // SAFETY: table walk with interrupts masked (main context under cli, a
    // syscall, or the tick handler); the pointer stays owned by the table.
    unsafe {
        let table = &mut *addr_of_mut!(TABLE);
        let n = table.len();
        if n == 0 {
            return None;
        }
        let start = table.iter().position(|p| p.pid == after).unwrap_or(n - 1);
        let mut best: Option<*mut Process> = None;
        let mut best_key = (u8::MAX, u8::MAX);
        let now = crate::arch::clock::now_ns();
        for k in 1..=n {
            let p = &mut *table[(start + k) % n];
            if p.pid == after || p.state != State::Ready || p.prio > limit.0 {
                continue;
            }
            let key = (p.prio, rank(p, now));
            if key <= limit && (best.is_none() || key < best_key) {
                best_key = key;
                best = Some(p as *mut Process);
            }
        }
        best
    }
}

/// Park the running process for at least `ms` milliseconds and run somebody
/// else; the call returns once the process is woken and scheduled again.
/// `sleep(0)` is a `yield`.  A millisecond wrapper of `sleep_current_ns`.
pub fn sleep_current(ms: u64) {
    sleep_current_ns(ms.min(MAX_SLEEP_MS) * 1_000_000)
}

/// Park the running process for at least `ns` nanoseconds (one park is
/// capped at `MAX_SLEEP_MS`: the caller loops for longer sleeps) and run
/// somebody else; the call returns once the process is woken and scheduled
/// again.  `ns == 0` is a `yield`.
///
/// The wake-up is a clock deadline, not a tick count: with the one-shot
/// timer (hw/apic.rs) the process is woken within microseconds of it, and
/// in periodic mode by the first tick after it -- never before.  A process
/// can also be woken early (a signal, a futex wake): the call then returns
/// before the deadline, and callers that need the whole span re-check the
/// clock.
pub fn sleep_current_ns(ns: u64) {
    // SAFETY: as `yield_current`: interrupts are masked in the syscall path,
    // so the tick cannot slip between the state change and the switch.
    unsafe {
        let cur = CURRENT;
        if cur.is_null() {
            return;
        }
        if ns == 0 {
            return yield_current();
        }
        let ns = ns.min(MAX_SLEEP_MS * 1_000_000);
        // Without a fine clock `now_ns` is the tick count and can read up to
        // a tick behind the real time: pad by one so the sleep is never early.
        let pad = if crate::arch::clock::precise() { 0 } else { crate::hw::tick::TICK_NS };
        let wake = crate::arch::clock::now_ns() + ns + pad;
        (*cur).wake_ns = wake;
        (*cur).state = State::Sleeping;
        // One-shot timer: make sure it fires by then (no-op in periodic mode).
        crate::arch::irq::arm_timer_at(wake);
        match pick_ready((*cur).pid, u8::MAX) {
            Some(next) => {
                cpu_state_for(next);
                switch_ctx(&mut (*cur).saved, &(*next).saved);
            }
            None => switch_to_main(&mut (*cur).saved),
        }
        (*CURRENT).state = State::Running;
    }
}

/// `setprio`: a process may lower its own priority (raise the level number),
/// never raise it -- there are no users or permissions yet, so the safe rule
/// is that nobody can promote itself.  Returns the previous level, or a
/// negative errno.
pub fn setprio_current(new: u64) -> i64 {
    let Some(p) = current() else { return -(usermode::EFAULT) };
    if new >= PRIO_LEVELS as u64 {
        return -(usermode::EINVAL);
    }
    if (new as u8) < p.prio {
        return -(usermode::EPERM);
    }
    let old = p.prio;
    p.prio = new as u8;
    old as i64
}

/// The scheduling level of a nice value.  The scheduler is strict-priority,
/// so a level is a big step: ordinary values stay on the default one.
fn nice_level(nice: i8) -> u8 {
    match nice {
        10.. => PRIO_DEFAULT + 1,
        ..=-10 => PRIO_DEFAULT - 1,
        _ => PRIO_DEFAULT,
    }
}

const ESRCH: i64 = 3;
const EACCES: i64 = 13;
const PRIO_PROCESS: u64 = 0;
const PRIO_PGRP: u64 = 1;
const PRIO_USER: u64 = 2;

/// Whether `p` is one of the processes `which` / `who` name (`who` 0 = the
/// caller's own process, group or user).
fn prio_match(p: &Process, which: u64, who: u64, me: (u64, u64, u32)) -> bool {
    p.state != State::Zombie
        && match which {
            PRIO_PROCESS if who == 0 => p.tgid == me.0,
            PRIO_PROCESS => p.tgid == who || p.pid == who,
            PRIO_PGRP => p.pgid == if who == 0 { me.1 } else { who },
            _ => p.cred.uid == if who == 0 { me.2 } else { who as u32 },
        }
}

/// `getpriority(which, who)` (syscall 156): the best nice value among the
/// processes named, returned as 20 - nice (1..40) like Linux's raw call.
pub fn sys_getpriority(which: u64, who: u64) -> i64 {
    if which > PRIO_USER {
        return -EINVAL;
    }
    let Some(cur) = current() else { return -EFAULT };
    let me = (cur.tgid, cur.pgid, cur.cred.uid);
    let mut best: Option<i8> = None;
    // SAFETY: syscall context, IF=0; read-only walk.
    unsafe {
        for p in (*addr_of_mut!(TABLE)).iter() {
            if prio_match(p, which, who, me) {
                best = Some(best.map_or(p.nice, |b| b.min(p.nice)));
            }
        }
    }
    best.map_or(-ESRCH, |n| 20 - n as i64)
}

/// `setpriority(which, who, nice)` (syscall 155).  The nice value is clamped
/// to -20..19; only root may lower one or touch another user's process.
pub fn sys_setpriority(which: u64, who: u64, nice: u64) -> i64 {
    if which > PRIO_USER {
        return -EINVAL;
    }
    let nice = (nice as i32).clamp(-20, 19) as i8;
    let Some(cur) = current() else { return -EFAULT };
    let me = (cur.tgid, cur.pgid, cur.cred.uid);
    let euid = cur.cred.euid;
    let mut res = -ESRCH;
    // SAFETY: syscall context, IF=0; only the entries' own fields change.
    unsafe {
        for p in (*addr_of_mut!(TABLE)).iter_mut() {
            if !prio_match(p, which, who, me) {
                continue;
            }
            if euid != 0 && euid != p.cred.uid && euid != p.cred.euid {
                res = -(usermode::EPERM);
            } else if euid != 0 && nice < p.nice {
                res = -EACCES;
            } else {
                p.nice = nice;
                p.prio = nice_level(nice);
                if res == -ESRCH {
                    res = 0;
                }
            }
        }
    }
    res
}

/// Raise `sig` in process or thread `id` from the tick (POSIX timers): flips
/// bits only, no allocation, like `fire_itimers`.  A process-wide signal goes
/// to the first thread that does not block it, the leader otherwise.  False
/// when it was already pending (the caller counts an overrun).
pub fn raise_from_tick(id: u64, sig: u64, rec: signal::SigInfoRec) -> bool {
    let bit = 1u32 << sig;
    // SAFETY: tick handler, IF=0, structure unchanged.
    unsafe {
        let table = &mut *addr_of_mut!(TABLE);
        let takes = |p: &Process| p.state != State::Zombie && (p.tgid == id || p.pid == id);
        let i = table
            .iter()
            .position(|p| takes(p) && !(p.leader_exited) && p.signals.blocked & bit == 0)
            .or_else(|| table.iter().position(|p| takes(p)));
        let Some(i) = i else { return true };
        let p = &mut table[i];
        if p.signals.pending & bit != 0 {
            return false;
        }
        match p.signals.handler_of(sig) {
            signal::SIG_IGN => return true,
            0 if p.signals.blocked & bit == 0 => {
                // Ignored by default: SIGCHLD, SIGCONT, SIGURG, SIGWINCH.
                if !matches!(sig, signal::SIGCHLD | 18 | signal::SIGURG | signal::SIGWINCH) {
                    p.signals.dflt_pending |= bit;
                }
            }
            _ => {
                p.signals.pending |= bit;
                p.signals.info[sig as usize] = rec;
            }
        }
        if p.state == State::Sleeping {
            p.state = State::Ready;
        }
        true
    }
}

/// Wake every sleeper whose deadline is `now_ns` or earlier, and answer the
/// earliest deadline among those still asleep (None when nobody sleeps on
/// one) -- the one-shot timer arms itself for it.  Timer handler, IF=0;
/// only flips `state`, never changes the table's structure.
pub fn wake_due(now_ns: u64) -> Option<u64> {
    let mut earliest: Option<u64> = None;
    // SAFETY: structure changes are made with interrupts masked (spawn,
    // reap, kill), so this walk cannot overlap one.
    unsafe {
        for p in (*addr_of_mut!(TABLE)).iter_mut() {
            if p.state != State::Sleeping || p.wake_ns == 0 {
                continue;
            }
            if now_ns >= p.wake_ns {
                p.state = State::Ready;
                p.woken_ns = if stall::on() { now_ns } else { 0 };
            } else {
                earliest = Some(earliest.map_or(p.wake_ns, |e| e.min(p.wake_ns)));
            }
        }
    }
    earliest
}

/// Raise SIGALRM for every process whose real-time interval timer is due.
/// Tick handler, IF=0: only flips signal bits and `state`, like
/// `wake_due`; the death of a default-action process happens later,
/// in process context.
fn fire_itimers(now: u64) {
    const SIGALRM_BIT: u32 = 1 << signal::SIGALRM;
    // SAFETY: as wake_due.
    unsafe {
        for p in (*addr_of_mut!(TABLE)).iter_mut() {
            if p.itimer_next == 0 || now < p.itimer_next || p.state == State::Zombie {
                continue;
            }
            p.itimer_next = if p.itimer_interval > 0 { now + p.itimer_interval } else { 0 };
            match p.signals.handler_of(signal::SIGALRM) {
                signal::SIG_IGN => {}
                // Blocked with the default action: queue it (signalfd /
                // sigtimedwait see it; `deliver` kills on unblock).
                0 if p.signals.blocked & SIGALRM_BIT != 0 => p.signals.pending |= SIGALRM_BIT,
                0 => p.signals.dflt_pending |= SIGALRM_BIT,
                _ => p.signals.pending |= SIGALRM_BIT,
            }
            if p.state == State::Sleeping {
                p.state = State::Ready; // the sleep ends early, as for any signal
            }
        }
    }
}

/// Microseconds per scheduler tick (the PIT runs at `tick::HZ`).
const US_PER_TICK: u64 = 1_000_000 / crate::hw::tick::HZ;

fn timeval_to_ticks(sec: i64, usec: i64) -> Option<u64> {
    if sec < 0 || !(0..1_000_000).contains(&usec) {
        return None;
    }
    let us = (sec as u64).min(1 << 32) * 1_000_000 + usec as u64;
    if us == 0 {
        return Some(0);
    }
    Some(us.div_ceil(US_PER_TICK))
}

fn ticks_to_tv_bytes(t: u64) -> [u8; 16] {
    let us = t * US_PER_TICK;
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&((us / 1_000_000) as i64).to_le_bytes());
    b[8..].copy_from_slice(&((us % 1_000_000) as i64).to_le_bytes());
    b
}

/// The itimerval of the running process's ITIMER_REAL: interval, then the
/// time left until the next expiry.
fn itimer_value(cur: &Process) -> [u8; 32] {
    let left = cur.itimer_next.saturating_sub(crate::hw::tick::ticks());
    let mut b = [0u8; 32];
    b[..16].copy_from_slice(&ticks_to_tv_bytes(cur.itimer_interval));
    b[16..].copy_from_slice(&ticks_to_tv_bytes(if cur.itimer_next == 0 { 0 } else { left.max(1) }));
    b
}

const ITIMER_REAL: u64 = 0;

/// `getitimer(which, &itimerval)` (syscall 71).  Only ITIMER_REAL exists.
pub fn sys_getitimer(which: u64, buf: u64) -> i64 {
    if which != ITIMER_REAL {
        return -EINVAL;
    }
    let Some(cur) = current() else { return -EFAULT };
    let v = itimer_value(cur);
    let Some(aspace) = cur.aspace.as_ref() else { return -EFAULT };
    if buf == 0 || !aspace.ensure_writable(buf) || !aspace.write(buf, &v, false) {
        return -EFAULT;
    }
    0
}

/// `setitimer(which, &new, &old)` (syscall 70): arm, re-arm or (value 0)
/// disarm the real-time timer; `old` gets the previous setting.  What
/// mlibc's alarm() is built on.
pub fn sys_setitimer(which: u64, new_p: u64, old_p: u64) -> i64 {
    if which != ITIMER_REAL {
        return -EINVAL;
    }
    let Some(cur) = current() else { return -EFAULT };
    let mut nv = [0u8; 32];
    if new_p == 0 {
        return -EFAULT;
    }
    {
        let Some(aspace) = cur.aspace.as_ref() else { return -EFAULT };
        if !aspace.read(new_p, &mut nv) {
            return -EFAULT;
        }
    }
    let i64_at = |o: usize| i64::from_le_bytes(nv[o..o + 8].try_into().unwrap());
    let (Some(interval), Some(value)) =
        (timeval_to_ticks(i64_at(0), i64_at(8)), timeval_to_ticks(i64_at(16), i64_at(24)))
    else {
        return -EINVAL;
    };
    let old = itimer_value(cur);
    if old_p != 0 {
        let Some(aspace) = cur.aspace.as_ref() else { return -EFAULT };
        if !aspace.ensure_writable(old_p) || !aspace.write(old_p, &old, false) {
            return -EFAULT;
        }
    }
    let flags = crate::arch::irq::save_disable();
    if value == 0 {
        cur.itimer_next = 0;
        cur.itimer_interval = 0;
    } else {
        // +1: never fire early by a partial tick (itimers count ticks).
        cur.itimer_next = crate::hw::tick::ticks() + value + 1;
        cur.itimer_interval = interval;
    }
    // SAFETY: restoring the flags cli_save returned.
    unsafe { crate::arch::irq::restore(flags) };
    0
}

/// Turn a process into a zombie: outcome, death order, address space freed
/// (its Drop releases the COW-shared leaves, mem/cow.rs) and descriptors
/// released (phase 2.6: POSIX closes everything at death -- the last clone
/// of each description is what closes the file / pipe end).  Everything
/// that terminates a process funnels here (exit, watchdog, fault
/// containment, signals, the shell's kill).
fn zombify_common(p: &mut Process, outcome: Outcome) {
    p.outcome = outcome;
    p.state = State::Zombie;
    p.exit_seq = next_exit_seq();
    // Its futex waiter (if any) goes with it: a dead process waits on
    // nothing, and a wake must not count a corpse (phase 3.2).
    crate::user::futex::on_death(p.pid);
    // Likewise a socket wait (user/fd/unix.rs): off the parked list *before*
    // the descriptors go, because closing the last socket wakes the parked
    // processes -- and the dying one must not be among them.
    crate::user::fd::unix::parked_leave(p.pid);
    drop(p.aspace.take());
    p.fds.release();
}

/// Bookkeeping after `pid` died: its children are adopted by the kernel
/// (ppid 0, the shell reaps them), a parent parked in `wait` is woken when
/// the child matches, and a listening parent gets a pending SIGCHLD.
///
/// # Safety
/// Interrupts masked; called after the dying process was zombified.
unsafe fn after_death(pid: u64) {
    // SAFETY: as the safety contract.
    unsafe {
        let table = &mut *addr_of_mut!(TABLE);
        // A live init (not the dying pid itself) adopts what is left behind
        // (phase 3.3): it reaps through `wait()`, like every unix.  Without
        // one the kernel does (ppid 0, the kernel shell reaps them).
        let adopt = init_pid().filter(|a| *a != pid);
        // 1. find the parent (it zombified already, so its ppid is final)
        //    -- and whether the dying process was a session leader with a
        //    controlling terminal (phase 3.3.4: the group that held the
        //    terminal's foreground hears about the loss through SIGHUP).
        let mut ppid = 0;
        let mut dead_sid_ctty = None;
        for q in table.iter() {
            if q.pid == pid {
                ppid = q.ppid;
                if q.sid == q.pid && q.ctty != 0 {
                    dead_sid_ctty = Some((q.sid, q.ctty));
                }
                break;
            }
        }
        // 2a. a kernel-born process (ppid 0) that is not init itself is
        //     handed to init as well, so its zombie is reapable by the
        //     session's `wait` loop
        if ppid == 0 {
            if let Some(a) = adopt {
                for q in table.iter_mut() {
                    if q.pid == pid {
                        q.ppid = a;
                        break;
                    }
                }
                ppid = a;
            }
        }
        // 2b. orphans: adopted by init when one is alive, by the kernel
        //     (ppid 0) otherwise
        for q in table.iter_mut() {
            if q.ppid == pid && q.state != State::Zombie {
                q.ppid = adopt.unwrap_or(0);
            }
        }
        // 3. wake the waiting parent / raise SIGCHLD
        if ppid != 0 {
            // The parent is a process, so every thread of its group is a
            // candidate (phase 4.2): any of them may be the one parked in
            // wait(), and the SIGCHLD goes to the first thread that is still
            // a live one.  A plain process is a group of one: the same walk
            // as ever.
            let mut raised = false;
            for q in table.iter_mut() {
                if q.tgid == ppid && q.state != State::Zombie {
                    if TRACE_INIT {
                        crate::kprintln!("[trace] exit pid={} -> parent {} state={} wait_pid={} blocked={:#x}", pid, q.pid, q.state as u8, q.wait_pid, q.signals.blocked);
                    }
                    if q.state == State::Waiting && (q.wait_pid == 0 || q.wait_pid == pid) {
                        q.state = State::Ready;
                    }
                    // A handler, or a *blocked* SIGCHLD: busybox init blocks it
                    // and collects it with sigtimedwait -- without this it
                    // never learns that its login exited and never respawns.
                    if !raised
                        && !q.leader_exited
                        && (q.signals.handler_of(SIGCHLD) != 0 || q.signals.blocked & (1 << SIGCHLD) != 0)
                    {
                        q.signals.pending |= 1 << SIGCHLD;
                        raised = true;
                    }
                }
            }
        }
        // 4. a session leader that held a controlling terminal is gone
        //    (phase 3.3.4): the foreground group of that terminal gets
        //    SIGHUP -- the ^C of last resort, the one a shell's children
        //    cannot miss -- and the claim goes back to unclaimed, so the
        //    next session starts from a clean terminal.
        if let Some((_sid, ctty)) = dead_sid_ctty {
            let which = match ctty {
                1 => crate::user::tty::Term::Console,
                2 => crate::user::tty::Term::Serial,
                v if v >= 3 => crate::user::tty::Term::Pty((v - 3) as usize),
                _ => crate::user::tty::Term::Serial,
            };
            let fg = crate::user::tty::fg_pgrp(which);
            crate::user::tty::set_fg(which, 0);
            if fg != 0 {
                crate::user::signal::signal_pgrp(fg, crate::user::signal::SIGHUP);
            }
        }
    }
}

/// End the current process and go back to the main context.  Never returns
/// to the caller: the process is a zombie, the scheduler will not pick it
/// again; its kernel stack is freed by the reaper (or by its parent's
/// `wait`).  The address space is freed here (its Drop walks the tables
/// through the shared direct map, so it works from any of our CR3s), the
/// parent is woken and told, the children are adopted.
pub fn exit_current(outcome: Outcome) -> ! {
    // SAFETY: the running process exists; interrupts are masked on every
    // exit path (syscall SFMASK, exception entry, tick handler).
    unsafe {
        let cur = CURRENT;
        if cur.is_null() {
            // A ring 3-style exit with no process: kernel bug, but do not
            // take the kernel down for user bookkeeping.
            crate::kprintln!("\nkernel: exit with no running process, parking");
            crate::arch::irq::park();
        }
        let pid = (*cur).pid;
        let tgid = (*cur).tgid;
        // Phase 4.2: exit(2) and every fatal path end the whole thread group
        // -- a process with no threads left is what dies.  The other workers
        // go first (their descriptor handles and tables drop with them).
        kill_workers_except(tgid, pid);
        if pid == tgid {
            let p = &mut *cur;
            // crate::kprintln!(
            //     "[exit] pid={} outcome={:?} (used {} user {} sys {})",
            //     pid, outcome, p.used, p.user_used, p.sys_used
            // );
            zombify_common(p, outcome);
            after_death(pid);
        } else {
            // A worker ended the process (a fault, exit(2), a fatal signal):
            // the leader's entry is the one the parent waits on, so it takes
            // the outcome and the notification; this thread's own entry is a
            // plain corpse that the sweep frees.
            for q in (*addr_of_mut!(TABLE)).iter_mut() {
                if q.pid == tgid && q.state != State::Zombie {
                    zombify_common(q, outcome);
                    break;
                }
            }
            zombify_common(&mut *cur, Outcome::Killed);
            after_death(tgid);
        }
        // Abandon this stack; execution continues in run_until_idle.
        switch_to_main(&mut (*cur).saved);
        // Only reachable if a bug resurrected a zombie: park defensively.
        crate::arch::irq::park();
    }
}

// ------------------------------------------------------ threads (phase 4.2)

/// Zombify every live worker of group `tgid` except `keep` (the caller, or
/// 0 for none).  The leader's entry is never touched here: its owner decides
/// how the group's process ends.  Interrupts masked; none of them is the
/// running thread unless it is `keep`.
///
/// # Safety
/// Interrupts masked, single CPU; `keep` is the running thread or 0.
unsafe fn kill_workers_except(tgid: u64, keep: u64) {
    // SAFETY: as the contract; zombify_common only changes the entry itself
    // and the wait lists, never the table's structure.
    unsafe {
        for q in (*addr_of_mut!(TABLE)).iter_mut() {
            if q.tgid == tgid && q.pid != tgid && q.pid != keep && q.state != State::Zombie {
                zombify_common(q, Outcome::Killed);
            }
        }
    }
}

/// (live workers of `tgid` other than `me`, whether the leader parked).
///
/// # Safety
/// Interrupts masked, single CPU.
unsafe fn group_state(tgid: u64, me: u64) -> (usize, bool) {
    let mut workers = 0;
    let mut parked = false;
    // SAFETY: as the contract; read-only walk.
    unsafe {
        for q in (*addr_of_mut!(TABLE)).iter() {
            if q.tgid != tgid || q.state == State::Zombie {
                continue;
            }
            if q.pid == tgid {
                parked = q.leader_exited;
            } else if q.pid != me {
                workers += 1;
            }
        }
    }
    (workers, parked)
}

/// Free the corpses of worker threads (their stacks and PCBs).  A dying
/// worker is only ever flipped to Zombie -- it cannot free the stack it
/// still runs on -- and nobody `wait`s for it, so this is what reclaims it.
/// Safe from the main context and from any process: a zombie other than the
/// running thread is never switched to again.  Interrupts masked.
fn sweep_dead_threads() {
    // SAFETY: structure change with interrupts masked (every caller runs
    // with IF=0), single CPU; the running thread is skipped.
    unsafe {
        let table = &mut *addr_of_mut!(TABLE);
        let cur = CURRENT as *const Process;
        let mut i = 0;
        while i < table.len() {
            let dead = {
                let p = &*table[i];
                p.state == State::Zombie && p.tgid != p.pid && (p as *const Process) != cur
            };
            if dead {
                drop_reaped(table.remove(i));
            } else {
                i += 1;
            }
        }
    }
}

/// Store 0 at the running thread's `clear_child_tid` and wake the futex
/// waiters on it: how a joiner learns that the thread is gone, whatever its
/// libc's join is built on.  Must run before the address space handle drops.
///
/// # Safety
/// Interrupts masked, a user thread is running.
unsafe fn clear_child_tid_current() {
    // SAFETY: CURRENT is the running thread.
    unsafe {
        let cur = &mut *CURRENT;
        let addr = cur.clear_child_tid;
        if addr == 0 {
            return;
        }
        cur.clear_child_tid = 0;
        if let Some(a) = cur.aspace.as_ref() {
            if a.ensure_writable(addr) && a.write(addr, &0u32.to_le_bytes(), false) {
                crate::user::futex::wake_all_at(a.id(), addr);
            }
        }
    }
}

/// `thread_exit()` (syscall 106): end the calling thread only.  The last
/// thread of a group ends the process (status 0); a leader that leaves
/// while workers live parks until they are gone -- the POSIX rule for
/// pthread_exit in the main thread.  Never returns.
pub fn exit_thread_current() -> ! {
    // SAFETY: the running thread exists; interrupts are masked on every
    // syscall path (SFMASK).
    unsafe {
        let cur = CURRENT;
        if cur.is_null() {
            crate::kprintln!("\nkernel: thread_exit with no running process, parking");
            crate::arch::irq::park();
        }
        let pid = (*cur).pid;
        let tgid = (*cur).tgid;
        let (workers, parked) = group_state(tgid, pid);
        use crate::user::thread_core::{thread_exit, ThreadExit};
        match thread_exit(pid == tgid, workers, parked) {
            ThreadExit::ExitProcess => exit_current(Outcome::Exited(0)),
            ThreadExit::LeaderParks => {
                clear_child_tid_current();
                (*cur).leader_exited = true;
                (*cur).wait_pid = PARKED_LEADER;
                (*cur).state = State::Waiting;
                match pick_ready(pid, u8::MAX) {
                    Some(next) => {
                        cpu_state_for(next);
                        switch_ctx(&mut (*cur).saved, &(*next).saved);
                    }
                    None => switch_to_main(&mut (*cur).saved),
                }
                // Only the group's end can leave the park (it zombifies us
                // first); a resurrection is a bug: end the process.
                (*CURRENT).state = State::Running;
                exit_current(Outcome::Exited(0))
            }
            action => {
                clear_child_tid_current();
                if action == ThreadExit::DieAndExitProcess {
                    for q in (*addr_of_mut!(TABLE)).iter_mut() {
                        if q.pid == tgid && q.state != State::Zombie {
                            zombify_common(q, Outcome::Exited(0));
                            break;
                        }
                    }
                    zombify_common(&mut *cur, Outcome::Killed);
                    after_death(tgid);
                } else {
                    zombify_common(&mut *cur, Outcome::Killed);
                }
                switch_to_main(&mut (*cur).saved);
                crate::arch::irq::park();
            }
        }
    }
}

/// `set_tid_address(addr)` (syscall 107): remember where thread_exit stores
/// 0 and wakes the futex waiters; answers the caller's thread id.
pub fn set_tid_address(addr: u64) -> i64 {
    let Some(cur) = current() else { return -EFAULT };
    cur.clear_child_tid = addr;
    cur.pid as i64
}

/// Highest address a user pointer / stack pointer / TLS base may hold: they
/// end up in RSP, in the FS base MSR and in an iretq frame, where a
/// non-canonical value would fault inside the kernel.
const USER_ADDR_LIMIT: u64 = 0x0000_8000_0000_0000;

/// `clone(flags, stack, ptid, ctid, tls)` (syscall 104, the Linux x86-64
/// argument order): create a thread of the caller's group.  The child shares
/// the address space and (CLONE_FILES) the descriptor table, runs on `stack`
/// with rax = 0, and gets `tls` as its FS base (CLONE_SETTLS).  Answers the
/// new thread id, which the parent also finds at `ptid`
/// (CLONE_PARENT_SETTID, stored before the child can run).
///
/// What a thread does NOT share here: cwd, umask, credentials, process
/// group / session and the controlling terminal are copied at clone, not
/// shared afterwards; signal dispositions are propagated by sigaction, the
/// pending set and the mask are the thread's own.
pub fn clone_current(frame: &TrapFrame, flags: u64, stack: u64, ptid: u64, ctid: u64, tls: u64) -> i64 {
    let spec = match crate::user::thread_core::parse_clone(flags) {
        Ok(s) => s,
        Err(e) => return e,
    };
    if stack >= USER_ADDR_LIMIT || tls >= USER_ADDR_LIMIT {
        return -EINVAL;
    }
    let Some(cur) = current() else { return -EFAULT };
    if cur.aspace.is_none() {
        return -EFAULT; // a kernel thread cannot clone
    }
    // Process limit: reclaim the corpses first, they count against it.
    sweep_dead_threads();
    // SAFETY: syscall context, read-only length probe of the table.
    if unsafe { (*addr_of_mut!(TABLE)).len() } >= MAX_PROCS {
        return -EAGAIN;
    }
    // The new thread's id is the next pid: knowing it lets the id be stored
    // for the child *before* the entry exists, so a bad pointer fails the
    // call with nothing to undo.
    // SAFETY: syscall context, IF=0, single CPU.
    let tid = unsafe { NEXT_PID };
    {
        let Some(a) = cur.aspace.as_ref() else { return -EFAULT };
        for (on, addr) in [(spec.parent_settid, ptid), (spec.child_settid, ctid)] {
            if on && !(addr < USER_ADDR_LIMIT && a.ensure_writable(addr) && a.write(addr, &(tid as u32).to_le_bytes(), false)) {
                return -EFAULT;
            }
        }
        if spec.child_cleartid && !(ctid < USER_ADDR_LIMIT && a.ensure_writable(ctid)) {
            return -EFAULT;
        }
    }
    // The live x87 / SSE registers still hold what user code last ran.
    // SAFETY: the FPU is enabled for user processes.
    unsafe { cur.fpu.save() };

    let (name, prio) = (cur.name.clone(), cur.prio);
    let fpu = cur.fpu.snapshot();
    // Dispositions and the blocked mask carry over, pending starts empty.
    // The thread shares the address space, so the parent's alternate signal
    // stack would be shared too: the new thread starts without one
    // (sigaltstack(2): a CLONE_VM child has it disabled).
    let mut signals = cur.signals.fork_copy();
    signals.disable_altstack();
    let (argv, exe, umask) = (cur.argv.clone(), cur.exe.clone(), cur.umask);
    let rlim = cur.rlim;
    let (cred, suid, sgid) = (cur.cred, cur.suid, cur.sgid);
    let (pgid, sid, ctty) = (cur.pgid, cur.sid, cur.ctty);
    let (root, nice) = (cur.root.clone(), cur.nice);
    let (cwd, tgid, ppid, budget) = (cur.cwd.clone(), cur.tgid, cur.ppid, cur.budget);
    let (fs_base, gs_base) = (if spec.set_tls { tls } else { cur.fs_base }, cur.gs_base);
    let aspace = match cur.aspace.as_ref() {
        Some(a) => a.share(),
        None => return -EFAULT,
    };
    let fds = if spec.share_files { cur.fds.share() } else { cur.fds.fork_copy() };
    // The heap bounds live in the leader (brk_bounds); the copies here only
    // seed the entry.
    let (brk_base, brk) = (cur.brk_base, cur.brk);

    // The child resumes as if clone() had just returned 0, on its own stack.
    let mut child_frame = *frame;
    child_frame.set_ret(0);
    child_frame.resume_flags(); // IF on, TF off
    if stack != 0 {
        child_frame.set_sp(stack);
    }
    match spawn_common(
        name,
        Some(aspace),
        Entry::UserFrame(child_frame),
        (0, 0),
        budget,
        prio,
        ppid,
        cwd,
        brk_base,
        brk,
    ) {
        Ok(pid) => {
            // Single CPU: the child cannot run before we yield, so the
            // fix-ups below happen-before its first switch.
            let _ = with_pid_mut(pid, |c| {
                c.tgid = tgid;
                c.fpu = fpu;
                c.signals = signals;
                c.fds = fds;
                c.fs_base = fs_base;
                c.gs_base = gs_base;
                c.argv = argv;
                c.exe = exe;
                c.umask = umask;
                c.root = root;
                c.nice = nice;
                c.rlim = rlim;
                c.cred = cred;
                c.suid = suid;
                c.sgid = sgid;
                c.pgid = pgid;
                c.sid = sid;
                c.ctty = ctty;
                c.clear_child_tid = if spec.child_cleartid { ctid } else { 0 };
            });
            pid as i64
        }
        Err("too many processes") => -EAGAIN,
        Err(_) => -ENOMEM,
    }
}

/// execve(2) in a threaded process (phase 4.2): the other threads end, the
/// caller (the leader) keeps the process.  Err(-ENOSYS) when the caller is
/// a worker -- the exec'ing thread taking over the leader's identity is not
/// served; fork first, then exec in the child.
pub fn exec_prepare() -> Result<(), i64> {
    let Some(cur) = current() else { return Err(-EFAULT) };
    if cur.pid != cur.tgid {
        return Err(-ENOSYS);
    }
    Ok(())
}

/// The point of no return of execve: end every worker of the caller's group.
pub fn exec_kill_workers() {
    let Some(cur) = current() else { return };
    let tgid = cur.tgid;
    cur.clear_child_tid = 0;
    cur.leader_exited = false;
    // SAFETY: syscall context, IF=0, the caller is the leader.
    unsafe { kill_workers_except(tgid, tgid) };
}

/// The heap bounds of the running thread's *process* (phase 4.2): threads
/// share one break, kept in the leader's entry.
pub fn brk_bounds() -> (u64, u64) {
    let Some(cur) = current() else { return (0, 0) };
    if cur.pid == cur.tgid {
        return (cur.brk_base, cur.brk);
    }
    let own = (cur.brk_base, cur.brk);
    with_pid_mut(cur.tgid, |p| (p.brk_base, p.brk)).unwrap_or(own)
}

/// Move the process's program break (see `brk_bounds`).
pub fn set_brk(new: u64) {
    let Some(cur) = current() else { return };
    if cur.pid == cur.tgid {
        cur.brk = new;
        return;
    }
    let tgid = cur.tgid;
    cur.brk = new;
    let _ = with_pid_mut(tgid, |p| p.brk = new);
}

/// Run `f` on every live thread of the caller's group except the caller
/// (sigaction propagating a disposition, setsid / setpgid keeping the group
/// consistent).  Interrupts are masked for the walk; `f` must not switch.
pub fn for_siblings(mut f: impl FnMut(&mut Process)) {
    let Some(cur) = current() else { return };
    let (tgid, me) = (cur.tgid, cur.pid);
    let flags = crate::arch::irq::save_disable();
    // SAFETY: table walk with interrupts masked; the callback only edits
    // the entry it is handed.
    unsafe {
        for q in (*addr_of_mut!(TABLE)).iter_mut() {
            if q.tgid == tgid && q.pid != me && q.state != State::Zombie {
                f(q);
            }
        }
    }
    // SAFETY: flags came from cli_save on this stack.
    unsafe { crate::arch::irq::restore(flags) };
}

/// Flip a *not running* process parked by a bounded wait (a futex, phase
/// 3.2) back to Ready, so the scheduler picks it up on its next pass.  A
/// process that is merely parked-and-about-to-recheck needs no flip; one
/// already Ready stays that way.
pub fn wake_parked(pid: u64) {
    let _ = with_pid_mut(pid, |p| {
        if p.state == State::Sleeping {
            p.state = State::Ready;
            p.woken_ns = if stall::on() { crate::arch::clock::now_ns() } else { 0 };
            RESCHED.store(true, Ordering::Relaxed);
        }
    });
}

/// True when `pid` names a live (non-zombie) process of the table.
pub fn has_live(pid: u64) -> bool {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: read-only walk with interrupts masked.
    let found = unsafe {
        let table = &*addr_of_mut!(TABLE);
        table.iter().any(|p| p.pid == pid && p.state != State::Zombie)
    };
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
    found
}

/// Set the pending bit of `sig` in `pid` when it has a handler for it
/// (sys_kill on another process).  Returns true when the bit was raised.
/// The siginfo is the kernel's own (`SI_KERNEL`): this is the entry point
/// of the kernel-side raisers (the VT switch); `sys_kill` uses
/// `post_signal_from` to name the sending process.
pub fn post_signal(pid: u64, sig: u64) -> bool {
    post_signal_from(pid, sig, signal::SigInfoRec::KERNEL)
}

/// `post_signal` with the siginfo (`si_code` / `si_pid` / `si_uid`) the
/// handler will see recorded alongside the pending bit.
pub fn post_signal_from(pid: u64, sig: u64, rec: signal::SigInfoRec) -> bool {
    use crate::user::thread_core::{pick_signal_thread, Candidate};
    let flags = crate::arch::irq::save_disable();
    // SAFETY: table walk with interrupts masked; state flips only.
    let raised = unsafe {
        let table = &mut *addr_of_mut!(TABLE);
        let mut raised = false;
        // A signal aimed at a process (phase 4.2) goes to ONE thread of its
        // group: the leader when it can take it, else a worker that does not
        // block it.  A plain process is a group of one.
        let mut members: Vec<*mut Process> = Vec::new();
        let mut cands: Vec<Candidate> = Vec::new();
        for p in table.iter_mut() {
            if p.tgid == pid && p.state != State::Zombie {
                let is_leader = p.pid == p.tgid;
                cands.push(Candidate {
                    is_leader,
                    blocked: p.signals.blocked,
                    parked: is_leader && p.leader_exited,
                });
                members.push(&mut **p as *mut Process);
            }
        }
        if let Some(i) = pick_signal_thread(&cands, sig) {
            let p = &mut *members[i];
            if p.signals.queues(sig) {
                p.signals.pending |= 1 << sig;
                p.signals.info[sig as usize] = rec;
                raised = true;
                // A parked process must see the bit now, not at its
                // next alarm: the read paths of a tty / pipe re-check
                // `interrupt_pending` after every park and answer
                // -EINTR (phase 3.3, the unix rule for interruptible
                // waits).  Flipping the state only short-circuits the
                // park -- the wake_ns bookkeeping needs no undo.
                if p.state == State::Sleeping {
                    p.state = State::Ready;
                }
            }
        }
        raised
    };
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
    raised
}

/// Set the pending bit of `sig` in the ONE thread `tid` when it has a
/// handler (tgkill, phase 4.2).  True when the bit was raised.
pub fn post_signal_thread(tid: u64, sig: u64, rec: signal::SigInfoRec) -> bool {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: table walk with interrupts masked; state flips only.
    let raised = unsafe {
        let mut raised = false;
        for p in (*addr_of_mut!(TABLE)).iter_mut() {
            if p.pid == tid && p.state != State::Zombie {
                if p.signals.queues(sig) {
                    p.signals.pending |= 1 << sig;
                    p.signals.info[sig as usize] = rec;
                    raised = true;
                    if p.state == State::Sleeping {
                        p.state = State::Ready; // as post_signal: end the park early
                    }
                }
                break;
            }
        }
        raised
    };
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
    raised
}

/// Terminate a *not currently running* process with a signal (sys_kill's
/// default action, the wait-deadlock guard).  Returns false when there is
/// no such live process.
pub fn signal_target(pid: u64, sig: u64) -> bool {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: the target cannot be CURRENT (single CPU, we are running);
    // the table walk and the zombify run with interrupts masked.
    let found = unsafe {
        let table = &mut *addr_of_mut!(TABLE);
        let mut found = false;
        // The whole group dies (phase 4.2): the leader's entry takes the
        // signal for the parent's wait, the workers are plain corpses.
        for p in table.iter_mut() {
            if p.tgid == pid && p.state != State::Zombie {
                if p.pid == pid {
                    zombify_common(p, Outcome::Signaled(sig));
                    found = true;
                } else {
                    zombify_common(p, Outcome::Killed);
                }
            }
        }
        if found {
            after_death(pid);
        }
        found
    };
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
    found
}

/// A write #PF in ring 3 may be a copy-on-write page of the running
/// process (fork, phase 2.5): try to service it.  True = resolved, the
/// faulting store re-executes.
pub fn handle_cow_current(cr2: u64) -> bool {
    let Some(cur) = current() else { return false };
    let Some(aspace) = cur.aspace.as_ref() else { return false };
    // SAFETY: interrupt path (IF=0) with the faulting process's CR3 live,
    // exactly what the COW fault handler expects.
    unsafe { aspace.handle_cow_fault(cr2) }
}

/// Free the kernel stacks of dead processes.  Called from the main context
/// (run_until_idle / drain_and_reap), when nobody can be running on them.
fn reap() {
    // SAFETY: main context, no process on the CPU (we run on the boot
    // stack), so freeing a departed process's stack is safe.
    unsafe {
        let table = &mut *addr_of_mut!(TABLE);
        let mut i = 0;
        while i < table.len() {
            if table[i].state == State::Zombie {
                let p = table.remove(i);
                drop_reaped(p);
            } else {
                i += 1;
            }
        }
    }
}

/// Run the queue until every process has terminated, then return to the
/// caller (the shell).  Dead processes stay in the table with their outcome
/// until the caller reaps them (`drain_and_reap`, right after reading the
/// outcomes) -- so `ps` and the `user` command can still report them.
pub fn run_until_idle() {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: main context; every switch below runs with interrupts masked
    // and preserves the IF=0 invariant on both sides.
    unsafe {
        loop {
            // A worker thread that ended is a corpse nobody wait()s for
            // (phase 4.2): free its stack here, between two schedules.
            sweep_dead_threads();
            let table = &mut *addr_of_mut!(TABLE);
            if table.is_empty() {
                break;
            }
            // Best ready process (first in table order inside its level).
            match pick_ready(0, u8::MAX) {
                Some(next) => {
                    cpu_state_for(next);
                    switch_ctx(addr_of_mut!(MAIN_SAVED), &(*next).saved);
                    // Back from the process (it slept or died).  Loop.
                }
                None => {
                    if table.iter().any(|p| p.state == State::Sleeping) {
                        // Only sleepers left: let the tick wake one up.
                        if crate::net::background_pump() {
                            // Somebody may be ready now.  Let the clock in, or
                            // a flood of packets would stop it.
                            crate::arch::irq::enable();
                            core::hint::spin_loop();
                            crate::arch::irq::disable();
                            continue;
                        }
                        crate::fs::fsys::background_commit();
                        crate::arch::irq::idle_wait();
                    } else if table.iter().any(|p| p.state == State::Waiting) {
                        // Waiters whose children can never die for them
                        // (their children all wait too: a wait cycle).
                        // Terminate the waiters rather than wedge the
                        // machine; the shell reports them as killed by
                        // SIGKILL and the run ends.
                        let stuck: Vec<u64> = table
                            .iter()
                            .filter(|p| p.state == State::Waiting)
                            .map(|p| p.pid)
                            .collect();
                        crate::kprintln!(
                            "\nscheduler: wait deadlock (pids {:?}) -- terminating them",
                            stuck
                        );
                        for pid in stuck {
                            let _ = signal_target(pid, 9);
                        }
                    } else {
                        // Nobody ready, nobody sleeping, nobody waiting,
                        // nobody running (a process is Ready before it
                        // switches away, dead ones are zombies): all done.
                        break;
                    }
                }
            }
        }
        usermode::set_kstack_top(0);
        // The scheduler no longer runs to do it in the background.
        crate::fs::fsys::commit_now();
    }
    // SAFETY: flags came from cli_save on this stack.
    unsafe { crate::arch::irq::restore(flags) };
}

// ---------------------------------------------------------- kernel callbacks

/// Called by intr.rs for every exception raised in ring 3: end the process
/// (containment -- the kernel never panics because of user code).  The
/// caller filters NMI (vector 2) out before calling.  Never returns.
pub fn on_user_exception(frame: &mut TrapFrame) -> ! {
    exit_current(Outcome::Fault {
        vector: frame.trap_number(),
        err: frame.fault_code(),
        rip: frame.pc(),
        cr2: crate::arch::mmu::fault_addr(),
    });
}

/// Called from the tick handler (tick::on_tick), `from_user` = the tick
/// interrupted ring 3.  The tick EOI is already sent and interrupts are
/// masked in the handler, so switching away from the interrupt frame is safe
/// (the trap frame stays on the process's kernel stack; a dying process's
/// stack is freed by the reaper).
///
///   1. wake the sleepers whose time is up;
///   2. charge the running process one tick and kill it when its CPU budget
///      is gone (watchdog; user processes only);
///   3. preempt, only if the tick interrupted ring 3: when the slice is over
///      hand the CPU to a ready process of the same level or better, and
///      before that to a strictly better one (just woken, say).
pub fn on_tick(from_user: bool) {
    // SAFETY: handler context with IF=0; `CURRENT` and the table are only
    // changed with interrupts masked.
    unsafe {
        wake_due(crate::arch::clock::now_ns());
        fire_itimers(crate::hw::tick::ticks());
        crate::user::ptimer::tick();

        let cur = CURRENT;
        if cur.is_null() {
            return; // the shell or the idle loop was interrupted
        }
        (*cur).used += 1;
        // The rusage split (phase 3.4): the tick knows which side of the
        // ring boundary it caught the process on -- user ticks are
        // ru_utime, kernel ones ru_stime, exactly the shape wait4 reports.
        if from_user {
            (*cur).user_used += 1;
            // The idle loop never runs while something computes: keep DHCP,
            // router advertisements and pings going from here.  Ring 3 was
            // interrupted, so no kernel lock is held.
            crate::net::background_pump();
            crate::fs::fsys::background_commit();
        } else {
            (*cur).sys_used += 1;
        }
        // A SIGALRM with the default action ends a process that is
        // running user code right now (a sleeping one dies at its next
        // syscall return, see signal::deliver).
        if from_user {
            let s = &(*cur).signals;
            let m = s.dflt_pending & !s.blocked;
            if m != 0 {
                exit_current(Outcome::Signaled(m.trailing_zeros() as u64));
            }
        }
        if (*cur).aspace.is_some() && (*cur).used >= (*cur).budget {
            exit_current(Outcome::Timeout);
        }
        if (*cur).slice_left > 0 {
            (*cur).slice_left -= 1;
        }
        if !from_user {
            RESCHED.store(true, Ordering::Relaxed);
            return; // the kernel is not preemptible: on its way out
        }
        resched();
    }
}

/// Hand the CPU over when somebody deserves it more than the running process:
/// a better level, the same one with credit when this one has none, or, once
/// the slice is used up, anybody as good.
///
/// # Safety
/// Interrupts masked, about to return to the ring 3 of the running process.
unsafe fn resched() {
    RESCHED.store(false, Ordering::Relaxed);
    let cur = CURRENT;
    if cur.is_null() {
        return;
    }
    let ran = crate::arch::clock::now_ns().saturating_sub(RUN_SINCE_NS) as i64;
    let mine = ((*cur).prio, ((*cur).credit_ns <= ran) as u8);
    let over = (*cur).slice_left == 0;
    let limit = match mine {
        _ if over => mine,
        (prio, 1) => (prio, 0),
        (0, _) => return,
        (prio, _) => (prio - 1, u8::MAX),
    };
    match pick_ranked((*cur).pid, limit) {
        Some(next) => {
            (*cur).state = State::Ready;
            (*cur).preempts += 1;
            cpu_state_for(next);
            switch_ctx(&mut (*cur).saved, &(*next).saved);
            // Resumed: whoever switched back republished our CPU state.
            (*CURRENT).state = State::Running;
        }
        None if over => (*cur).slice_left = SLICE_TICKS, // nobody as good: new slice
        None => {}
    }
}

/// End of a system call or of a page fault: let a process that became ready
/// meanwhile run now rather than at the next tick.
#[inline]
pub fn resched_on_exit() {
    if RESCHED.load(Ordering::Relaxed) {
        // SAFETY: called with interrupts masked, right before ring 3.
        unsafe { resched() }
    }
}

/// A timer interrupt that is not a scheduler tick: the one-shot timer
/// (hw/apic.rs) fired for a sleeper's deadline and `wake_due` has already
/// made it Ready.  Nothing is charged -- the 10 ms cadence of `on_tick`
/// still owns time slices and CPU accounting -- but a woken process that is
/// better than the running one (`resched`) takes the CPU at once.  Same
/// context as `on_tick`: the EOI is sent, interrupts are masked, and the
/// kernel is not preemptible (`from_user` false: leave).
pub fn on_wake(from_user: bool) {
    // SAFETY: handler context with IF=0; `CURRENT` and the table are only
    // changed with interrupts masked.
    unsafe {
        if from_user {
            resched();
        } else {
            RESCHED.store(true, Ordering::Relaxed);
        }
    }
}

// ---------------------------------------------------------------- shell API

/// `kill <pid>`: terminate a process from the shell (main context).  The
/// process cannot be running: the queue is drained while the shell runs.
pub fn kill(pid: u64) -> bool {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: main context, no process on the CPU, interrupts masked.
    let found = unsafe {
        let table = &mut *addr_of_mut!(TABLE);
        let mut found = false;
        // A whole thread group (phase 4.2): `pid` is the leader's.
        for p in table.iter_mut() {
            if p.tgid == pid && p.state != State::Zombie {
                zombify_common(p, Outcome::Killed);
                found |= p.pid == pid;
            }
        }
        if found {
            after_death(pid);
        }
        found
    };
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
    found
}

/// Drain the queue and reap everything (used by `usertest` between
/// scenarios, so the page-leak accounting sees a clean state).
pub fn drain_and_reap() {
    run_until_idle();
    let flags = crate::arch::irq::save_disable();
    // SAFETY: main context, no process on the CPU.
    reap();
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
}

/// True when process group `pgrp` has at least one live member whose
/// session is `sid` (the setpgid join rule: an existing group may only be
/// joined from inside its own session, phase 3.3.4).
pub fn group_exists_in_session(pgrp: u64, sid: u64) -> bool {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: read-only walk with interrupts masked.
    let found = unsafe {
        let table = &*addr_of_mut!(TABLE);
        table.iter().any(|p| {
            p.pgid == pgrp && p.sid == sid && p.state != State::Zombie
        })
    };
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
    found
}

/// The live pids of session `sid` (the TIOCSCTTY claim: the controlling
/// terminal belongs to the whole session, every member resolves
/// /dev/tty through it, phase 3.3.4).
pub fn session_pids(sid: u64) -> Vec<u64> {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: read-only walk with interrupts masked.
    let out = unsafe {
        let table = &*addr_of_mut!(TABLE);
        table
            .iter()
            .filter(|p| p.sid == sid && p.state != State::Zombie)
            .map(|p| p.pid)
            .collect()
    };
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
    out
}