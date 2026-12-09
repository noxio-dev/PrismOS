# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Phase 5.1's first program: assembled and linked ON PrismOS, by the
# native `as` and `ld` (the cross-built binutils 2.44 of ports/binutils),
# then run by the kernel.
#
#   as -o hello.o hello.s
#   ld -pie --no-dynamic-linker -z separate-code -z max-page-size=4096 \
#      -z noexecstack -z norelro -e _start -o hello hello.o
#   ./hello
#
# No libc: the two PrismOS system calls it needs, straight from the ABI of
# docs/SYSCALLS.md -- write (1) and exit (0).  Position independent (the
# message is reached rip-relative), so the static PIE needs no relocation
# at all.
	.text
	.globl	_start
	.type	_start, @function
_start:
	movl	$1, %eax		# write(fd, buf, len)
	movl	$1, %edi		#   fd 1: the console
	leaq	msg(%rip), %rsi
	movl	$msglen, %edx
	syscall
	xorl	%eax, %eax		# exit(code)
	xorl	%edi, %edi		#   status 0
	syscall
.Lhang:					# exit never returns
	jmp	.Lhang
	.size	_start, . - _start

	.section .rodata
msg:
	.ascii	"assembled and linked on PrismOS\n"
	.set	msglen, . - msg

	.section .note.GNU-stack,"",@progbits
