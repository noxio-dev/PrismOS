// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Interrupt entry and dispatch: ISR stubs, the common prologue/epilogue,
// exception handlers with a full register dump, and the IRQ dispatch table.
// The tables themselves live in gdt.rs / tss.rs / idt.rs.
//
// Entry path: IDT gate -> naked stub -> isr_common -> isr_handler(frame).
//
// Ring 3: `isr_common` swaps GS whenever the trapped context comes from user
// mode (the saved CS at [rsp+24] has RPL 3), so the kernel always runs with
// its own GS base, and swaps back on the way out (see user/usermode.rs for
// the per-CPU block and the GS convention).  Any exception raised in ring 3
// becomes a signal for the program (`deliver_user_fault`), or kills it when
// it has no handler; never a kernel panic.

use core::arch::{asm, naked_asm};
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicU32, Ordering};

#[allow(dead_code)]
pub const IRQ_BASE: u8 = 0x20; // after the 8259 remap
pub const N_IRQ: usize = 16;

// ------------------------------------------------------------------- frame

/// Register state pushed by the stub prologue.  `dummy` exists so the whole
/// register block is a multiple of 16 bytes: the CPU guarantees a 16-byte
/// aligned RSP at interrupt entry, the stubs push 16 bytes (error code +
/// vector) and the prologue 128 bytes of registers, so the `call` to the
/// dispatcher happens on an ABI-aligned stack.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct IsrFrame {
    pub dummy: u64,
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub vector: u64,
    pub errcode: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

const MSI_FIRST: usize = crate::hw::msi::FIRST as usize;

// ------------------------------------------------------------ IRQ registry

pub type IrqHandler = fn(&mut IsrFrame);

static mut IRQ_TABLE: [Option<IrqHandler>; N_IRQ] = [None; N_IRQ];

/// Register `handler` for IRQ `irq` (0..16).  Call before unmasking the line.
pub fn register_irq(irq: u8, handler: IrqHandler) {
    assert!((irq as usize) < N_IRQ, "irq out of range");
    // SAFETY: boot-time or IRQ-masked context.
    unsafe { (*addr_of_mut!(IRQ_TABLE))[irq as usize] = Some(handler) };
}

/// Delivery count per IRQ line, for `sh` introspection.
pub static IRQ_COUNTS: [AtomicU32; N_IRQ] = [const { AtomicU32::new(0) }; N_IRQ];

// ------------------------------------------------------------------ stubs

/// Stub for vectors without a CPU-pushed error code: push a 0 placeholder
/// first, then the vector number, then jump to the common prologue.  Final
/// stack (low to high): vector, error, rip, cs, rflags, rsp, ss.
macro_rules! stub {
    ($name:ident, $vec:expr) => {
        #[unsafe(naked)]
        pub(super) unsafe extern "C" fn $name() {
            naked_asm!(
                "push 0",
                "push {}",
                "jmp {}",
                const $vec,
                sym isr_common,
            );
        }
    };
}

/// Stub for vectors the CPU pushes an error code for (8, 10-14, 17): the
/// code is already under RIP, only the vector number is needed.
macro_rules! stub_err {
    ($name:ident, $vec:expr) => {
        #[unsafe(naked)]
        pub(super) unsafe extern "C" fn $name() {
            naked_asm!(
                "push {}",
                "jmp {}",
                const $vec,
                sym isr_common,
            );
        }
    };
}

// CPU exceptions 0..=20.
stub!(stub_de, 0);
stub!(stub_db, 1);
stub!(stub_nmi, 2);
stub!(stub_bp, 3);
stub!(stub_of, 4);
stub!(stub_br, 5);
stub!(stub_ud, 6);
stub!(stub_nm, 7);
stub_err!(stub_df, 8);
stub!(stub_co, 9);
stub_err!(stub_ts, 10);
stub_err!(stub_np, 11);
stub_err!(stub_ss, 12);
stub_err!(stub_gp, 13);
stub_err!(stub_pf, 14);
stub!(stub_rv, 15);
stub!(stub_mf, 16);
stub_err!(stub_ac, 17);
stub!(stub_mc, 18);
stub!(stub_xm, 19);
stub!(stub_ve, 20);

// LAPIC timer and spurious vector (apic.rs).
stub!(stub_apic_timer, 0x30);
stub!(stub_spurious, 0xFF);

// AHCI disk completion (MSI, phase 1.5).
stub!(stub_ahci, 0x31);

// SMP (phase 1.5): per-AP LAPIC timer and inter-processor interrupts.
stub!(stub_ap_timer, 0x32);
stub!(stub_ap_ipi, 0x33);

/// Message-signalled interrupts (hw/msi.rs): one stub per vector.
#[unsafe(naked)]
unsafe extern "C" fn stub_msi<const VEC: u64>() {
    naked_asm!("push 0", "push {}", "jmp {}", const VEC, sym isr_common);
}

macro_rules! msi_stubs {
    ($($v:literal)*) => { [$(stub_msi::<$v>),*] };
}

pub(super) static MSI_STUBS: [unsafe extern "C" fn(); crate::hw::msi::VECTORS] = msi_stubs!(
    0x40 0x41 0x42 0x43 0x44 0x45 0x46 0x47
    0x48 0x49 0x4A 0x4B 0x4C 0x4D 0x4E 0x4F
    0x50 0x51 0x52 0x53 0x54 0x55 0x56 0x57
    0x58 0x59 0x5A 0x5B 0x5C 0x5D 0x5E 0x5F
);

// IRQ lines 0..15 after the 8259 remap.
stub!(stub_irq0, 0x20);
stub!(stub_irq1, 0x21);
stub!(stub_irq2, 0x22);
stub!(stub_irq3, 0x23);
stub!(stub_irq4, 0x24);
stub!(stub_irq5, 0x25);
stub!(stub_irq6, 0x26);
stub!(stub_irq7, 0x27);
stub!(stub_irq8, 0x28);
stub!(stub_irq9, 0x29);
stub!(stub_irq10, 0x2A);
stub!(stub_irq11, 0x2B);
stub!(stub_irq12, 0x2C);
stub!(stub_irq13, 0x2D);
stub!(stub_irq14, 0x2E);
stub!(stub_irq15, 0x2F);

/// Common prologue/epilogue (naked).  The push order is the reverse of the
/// `IsrFrame` field order; the pops mirror it exactly.  The conditional
/// `swapgs` pair (CS RPL 3 test) keeps the kernel on its own GS base while
// it handles a trap from ring 3, and hands the user's value back before
/// `iretq`.
#[unsafe(naked)]
unsafe extern "C" fn isr_common() {
    naked_asm!(
        "test qword ptr [rsp + 24], 3", // saved CS RPL 3?  (cs is [rsp+24])
        "jz 2f",
        "swapgs",
        "2:",
        "push r15",
        "push r14",
        "push r13",
        "push r12",
        "push r11",
        "push r10",
        "push r9",
        "push r8",
        "push rbp",
        "push rdi",
        "push rsi",
        "push rdx",
        "push rcx",
        "push rbx",
        "push rax",
        "push 0",            // dummy: keeps the stack 16-byte aligned for the call
        "mov rdi, rsp",
        "cld",
        "call {}",
        "add rsp, 8",        // drop dummy
        "pop rax",
        "pop rbx",
        "pop rcx",
        "pop rdx",
        "pop rsi",
        "pop rdi",
        "pop rbp",
        "pop r8",
        "pop r9",
        "pop r10",
        "pop r11",
        "pop r12",
        "pop r13",
        "pop r14",
        "pop r15",
        "add rsp, 16",       // drop vector + error code
        "test qword ptr [rsp + 8], 3", // returning to ring 3?  (cs at [rsp+8])
        "jz 3f",
        "swapgs",
        "3:",
        "iretq",
        sym isr_handler,
    );
}

// ---------------------------------------------------------------- dispatch

fn exception_name(v: u8) -> &'static str {
    match v {
        0 => "#DE divide error",
        1 => "#DB debug",
        2 => "NMI",
        3 => "#BP breakpoint",
        4 => "#OF overflow",
        5 => "#BR bound range",
        6 => "#UD invalid opcode",
        7 => "#NM device not available",
        8 => "#DF double fault",
        9 => "coprocessor segment overrun",
        10 => "#TS invalid tss",
        11 => "#NP segment not present",
        12 => "#SS stack fault",
        13 => "#GP general protection",
        14 => "#PF page fault",
        15 => "reserved",
        16 => "#MF x87",
        17 => "#AC alignment check",
        18 => "#MC machine check",
        19 => "#XM simd",
        20 => "#VE virtualization",
        _ => "exception",
    }
}

/// The Rust dispatcher called from `isr_common`.
extern "C" fn isr_handler(frame: &mut IsrFrame) {
    let v = frame.vector as u8;
    match v {
        0..=31 => handle_exception(frame),
        0x20..=0x2F => {
            let irq = v - 0x20;
            IRQ_COUNTS[irq as usize].fetch_add(1, Ordering::Relaxed);
            // Acknowledge the PIC first so the line can fire again while
            // the handler runs (classic EOI-first discipline).
            crate::arch::apic::eoi(irq);
            // SAFETY: IRQ table is written only at init with interrupts off.
            let table = unsafe { &*addr_of_mut!(IRQ_TABLE) };
            if let Some(h) = table[irq as usize] {
                h(frame);
            }
        }
        0x30 => crate::arch::apic::on_timer(frame.cs & 3 == 3),
        0x31 => {
            crate::hw::ahci::on_irq();
            crate::arch::apic::lapic_eoi();
        }
        0x32 => {
            crate::arch::smp::on_ap_timer();
            crate::arch::apic::lapic_eoi();
        }
        0x33 => {
            crate::arch::smp::on_ipi();
            crate::arch::apic::lapic_eoi();
        }
        _ if (MSI_FIRST..MSI_FIRST + crate::hw::msi::VECTORS).contains(&(v as usize)) => {
            crate::hw::msi::dispatch(v as usize - MSI_FIRST);
            crate::arch::apic::lapic_eoi();
            // May switch to a process the interrupt woke: nothing after it.
            crate::net::after_interrupt(frame.cs & 3 == 3);
        }
        0xFF => {} // spurious: no EOI by definition
        _ => {
            crate::kprintln!("\nunexpected interrupt vector {}", v);
            dump_frame(frame);
            super::irq::park();
        }
    }
    // The handlers above may have run other processes meanwhile; back here,
    // the interrupted one is the current one again.
    if v >= 0x20 && frame.cs & 3 == 3 {
        crate::user::signal::deliver_on_interrupt(frame);
    }
}

/// Exception entry: a few are recoverable test hooks, the rest are fatal.
/// Anything raised in ring 3 is the program's own fault: the process is
/// killed and the kernel returns to the scheduler (never a kernel panic).
/// Exception, since phase 2.5, a write #PF on a copy-on-write page (a fork
/// clone, mem/vmm.rs): the fault is serviced and the instruction retried
/// instead of ending the program.
fn handle_exception(frame: &mut IsrFrame) {
    let v = frame.vector as u8;
    if frame.cs & 3 == 3 && v != 2 {
        // NMI is never the program's fault; everything else ends it.
        // A *write* to a present page may be copy-on-write (a fork clone,
        // mem/vmm.rs): service it and retry the instruction instead.
        // Any #PF may be a demand fault (phase 6, mem/demand.rs): a lazy
        // anonymous page touched for the first time, or a page reclaim
        // swapped out that is coming back.  Service what a VMA vouches
        // for; everything else still ends the process (containment -- the
        // kernel never panics because of user code).
        if v == 14 {
            let cr2 = super::regs::read_cr2();
            crate::lib::stall::begin();
            let served = frame.errcode & 0x2 != 0 && crate::user::process::handle_cow_current(cr2)
                || crate::mem::demand::handle_user_fault(cr2, frame.errcode);
            crate::lib::stall::end(crate::lib::stall::FAULT);
            if served {
                crate::user::process::resched_on_exit();
                return;
            }
        }
        deliver_user_fault(frame);
        return;
    }
    match v {
        3 => {
            // int3 smoke test: #BP is a trap, the pushed RIP already sits
            // past the one-byte instruction -- just report and continue.
            crate::kprintln!("\ntrap #BP (int3) at {:#x}: handled, continuing", frame.rip);
        }
        14 => crate::mem::vmm::handle_page_fault(frame),
        0 => {
            // #DE from the `crash div` test: the instruction is a 3-byte
            // `div rax` (48 f7 f0).  Emulate "result 0" and move on.
            crate::kprintln!("\nexception #DE at {:#x}: divide by zero", frame.rip);
            frame.rax = 0;
            frame.rdx = 0;
            frame.rip += 3;
        }
        _ => {
            // Fatal: the interrupted code may hold the console lock and never
            // resumes, so break it or this report would spin forever.
            // SAFETY: this arm ends in park().
            unsafe { crate::console::break_print_lock() };
            crate::kprintln!(
                "\nexception {} ({}) at {:#x}, errcode {:#x}",
                v,
                exception_name(v),
                frame.rip,
                frame.errcode
            );
            if v == 14 {
                crate::kprintln!("cr2 = {:#x}", super::regs::read_cr2());
            }
            dump_frame(frame);
            if v == 13 {
                dump_gp_extra(frame);
            }
            super::irq::park();
        }
    }
}

/// An unserviced ring 3 exception: hand the program its signal (Linux's
/// signo / si_code / si_addr), or end it if it cannot take one.
fn deliver_user_fault(frame: &mut IsrFrame) {
    use crate::user::signal::{self, SIGBUS, SIGFPE, SIGILL, SIGSEGV, SIGTRAP, SI_KERNEL};
    let mut cr2 = 0;
    let (sig, code, addr) = match frame.vector {
        0 => (SIGFPE, 1, frame.rip),                  // FPE_INTDIV
        1 => (SIGTRAP, 2, frame.rip),                 // TRAP_TRACE
        3 => (SIGTRAP, SI_KERNEL, 0),
        6 => (SIGILL, 2, frame.rip),                  // ILL_ILLOPN
        12 => (SIGBUS, SI_KERNEL, 0),                 // #SS
        14 => {
            cr2 = super::regs::read_cr2();
            let vma = crate::user::process::current()
                .and_then(|p| p.aspace.as_ref())
                .and_then(|a| a.vm_find(cr2));
            match vma {
                Some(v) if v.kind == crate::mem::vma::VmaKind::Bus
                    && (frame.errcode & 0x2 == 0 || v.w)
                    && (frame.errcode & 0x10 == 0 || v.x) => (SIGBUS, 2, cr2), // BUS_ADRERR
                // Mapped or reserved: SEGV_ACCERR, else SEGV_MAPERR.
                _ if vma.is_some() || frame.errcode & 0x1 != 0 => (SIGSEGV, 2, cr2),
                _ => (SIGSEGV, 1, cr2),
            }
        }
        16 | 19 => (SIGFPE, fp_code(frame.vector), frame.rip),
        17 => (SIGBUS, 1, 0),                         // BUS_ADRALN
        _ => (SIGSEGV, SI_KERNEL, 0),                 // #GP and the rest
    };
    if signal::deliver_fault(frame, sig, code, addr, cr2) {
        return;
    }
    // Default action.  `Fault` keeps the vector for the report; a #PF that
    // means SIGBUS must say so in the wait status.
    if sig == SIGBUS && frame.vector == 14 {
        crate::user::process::exit_current(crate::user::process::Outcome::Signaled(SIGBUS));
    }
    crate::user::process::on_user_exception(frame);
}

/// `si_code` of an x87 (#MF) or SSE (#XM) exception, from the live status
/// word / MXCSR (the soft-float kernel has not touched them).
fn fp_code(vector: u64) -> i32 {
    let flags: u32 = if vector == 19 {
        let mut mxcsr = 0u32;
        // SAFETY: stores MXCSR into a local.
        unsafe { asm!("stmxcsr [{}]", in(reg) &mut mxcsr, options(nostack)) };
        mxcsr & !(mxcsr >> 7)
    } else {
        let (sw, cw): (u16, u16);
        let mut ctl = 0u16;
        // SAFETY: reads the x87 status and control words.
        unsafe {
            asm!("fnstsw ax", out("ax") sw, options(nomem, nostack));
            asm!("fnstcw [{}]", in(reg) &mut ctl, options(nostack));
        }
        cw = ctl;
        u32::from(sw & !cw)
    };
    match () {
        _ if flags & 0x01 != 0 => 7, // FPE_FLTINV
        _ if flags & 0x04 != 0 => 3, // FPE_FLTDIV
        _ if flags & 0x08 != 0 => 4, // FPE_FLTOVF
        _ if flags & 0x12 != 0 => 5, // FPE_FLTUND (denormal / underflow)
        _ if flags & 0x20 != 0 => 6, // FPE_FLTRES
        _ => 7,
    }
}

/// Extra report for a #GP (the failure that only shows on some machines): the
/// CPU, the five words an `iretq` was about to pop (the faulting rsp points at
/// them when it is an iretq), the live GDT and the control registers.
fn dump_gp_extra(f: &IsrFrame) {
    let cpu = super::cpu::Cpu::detect();
    crate::kprintln!(
        "cpu {} / {} fam {:#x} model {:#x} step {}",
        cpu.vendor(),
        cpu.brand(),
        cpu.family(),
        cpu.model(),
        cpu.stepping()
    );
    // The frame an iretq pops sits at the faulting rsp; only read it when
    // that is a kernel-half address.
    if f.rsp >= 0xffff_8000_0000_0000 && f.rsp % 8 == 0 {
        // SAFETY: a kernel stack address the fault itself ran on; the five
        // words are the last 40 bytes of that stack.
        let w = unsafe { core::slice::from_raw_parts(f.rsp as *const u64, 5) };
        crate::kprintln!(
            "iretq frame @{:#x}: rip {:#x} cs {:#x} rfl {:#x} rsp {:#x} ss {:#x}",
            f.rsp, w[0], w[1], w[2], w[3], w[4]
        );
    }
    let mut gdtr = [0u8; 10];
    // SAFETY: SGDT stores 10 bytes into the buffer.
    unsafe { asm!("sgdt [{}]", in(reg) gdtr.as_mut_ptr(), options(nostack, preserves_flags)) };
    let limit = u16::from_le_bytes([gdtr[0], gdtr[1]]);
    let base = u64::from_le_bytes([gdtr[2], gdtr[3], gdtr[4], gdtr[5], gdtr[6], gdtr[7], gdtr[8], gdtr[9]]);
    crate::kprintln!("gdtr base {:#x} limit {:#x}", base, limit);
    if base >= 0xffff_8000_0000_0000 {
        for i in 0..5u64 {
            // SAFETY: the live GDT of this CPU is mapped in the kernel half.
            let d = unsafe { core::ptr::read_volatile((base + i * 8) as *const u64) };
            crate::kprintln!("  gdt[{:#04x}] = {:#018x}", i * 8, d);
        }
    }
    let (cr0, cr3, cr4): (u64, u64, u64);
    // SAFETY: reading control registers in ring 0.
    unsafe {
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags));
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
    }
    crate::kprintln!("cr0 {:#x} cr3 {:#x} cr4 {:#x}", cr0, cr3, cr4);
}

fn dump_frame(f: &IsrFrame) {
    crate::kprintln!(
        "rax {:#018x}  rbx {:#018x}  rcx {:#018x}\n\
         rdx {:#018x}  rsi {:#018x}  rdi {:#018x}\n\
         rbp {:#018x}  rsp {:#018x}  rfl {:#018x}\n\
         r8  {:#018x}  r9  {:#018x}  r10 {:#018x}\n\
         r11 {:#018x}  r12 {:#018x}  r13 {:#018x}\n\
         r14 {:#018x}  r15 {:#018x}\n\
         rip {:#018x}  cs  {:#06x}    ss  {:#06x}",
        f.rax, f.rbx, f.rcx, f.rdx, f.rsi, f.rdi, f.rbp, f.rsp, f.rflags, f.r8, f.r9, f.r10,
        f.r11, f.r12, f.r13, f.r14, f.r15, f.rip, f.cs, f.ss
    );
    if f.cs & 3 == 0 {
        crate::lib::kallsyms::trace(f.rip, f.rbp);
    }
}

// Portable accessors (same names as arch/arm64/frame.rs), so the syscall
// layer does not spell x86 register names.  Linux x86-64 syscall ABI:
// number in rax, arguments rdi rsi rdx r10 r8 r9, result in rax.
impl IsrFrame {
    /// Syscall number.
    #[inline]
    pub fn syscall_nr(&self) -> u64 {
        self.rax
    }

    /// Syscall argument `n` (0..=5).
    #[inline]
    pub fn arg(&self, n: usize) -> u64 {
        match n {
            0 => self.rdi,
            1 => self.rsi,
            2 => self.rdx,
            3 => self.r10,
            4 => self.r8,
            5 => self.r9,
            _ => 0,
        }
    }

    /// Set the syscall return value.
    #[inline]
    pub fn set_ret(&mut self, v: u64) {
        self.rax = v;
    }

    #[inline]
    pub fn pc(&self) -> u64 {
        self.rip
    }

    #[inline]
    pub fn sp(&self) -> u64 {
        self.rsp
    }
}

// More portable accessors (same names as arch/arm64/frame.rs): fault
// reporting and the few frame edits fork / clone / exec make.
impl IsrFrame {
    /// Did the interrupt / exception come from user mode?  (CS.RPL == 3.)
    #[inline]
    pub fn from_user(&self) -> bool {
        self.cs & 3 == 3
    }

    /// The CPU's trap number (x86: the IDT vector).
    #[inline]
    pub fn trap_number(&self) -> u64 {
        self.vector
    }

    /// The page-fault error code in x86 format: bit 0 present, 1 write,
    /// 2 user, 4 instruction fetch.  (Other ports synthesise this format.)
    #[inline]
    pub fn fault_code(&self) -> u64 {
        self.errcode
    }

    #[inline]
    pub fn set_sp(&mut self, v: u64) {
        self.rsp = v;
    }

    /// Resume with interrupts on and single-step off (RFLAGS.IF set, TF clear).
    #[inline]
    pub fn resume_flags(&mut self) {
        self.rflags = (self.rflags | 0x200) & !0x100;
    }

    /// Belt and braces: make sure the frame returns to ring 3.
    #[inline]
    pub fn ensure_user_mode(&mut self) {
        if self.cs & 3 != 3 {
            self.cs = super::usermode::USER_CS_RPL3;
            self.ss = super::usermode::USER_DS_RPL3;
        }
    }

    /// Print the general registers (fatal-fault report).
    pub fn dump_regs(&self) {
        crate::kprintln!(
            "rax {:#018x}  rbx {:#018x}  rcx {:#018x}  rdx {:#018x}\n\
             rsi {:#018x}  rdi {:#018x}  rbp {:#018x}  rsp {:#018x}",
            self.rax, self.rbx, self.rcx, self.rdx, self.rsi, self.rdi, self.rbp, self.rsp
        );
        if self.cs & 3 == 0 {
            crate::lib::kallsyms::trace(self.rip, self.rbp);
        }
    }
}
