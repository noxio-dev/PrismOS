# The start of a static program (gcc -static, -static-pie): Scrt1.o's _start,
# the kernel has done the relocations, and _init / _fini.
#
# gcc's crtbeginS.o registers the table of the C++ exceptions from the .init
# section.  In a dynamic program ld.so calls _init; in a static one mlibc runs
# .init_array only, and nothing caught an exception.  This object is the first
# of the link: its entry is the first to run, and the last at exit.
# (Once mlibc's static start calls _init itself, this entry has to go.)

	.section .text
	.global _start
	.type _start, @function
_start:
	mov %rsp, %rdi            # the initial stack, __mlibc_entry's argument
	lea main(%rip), %rsi      # main, RIP-relative
	call __mlibc_entry        # does not return
	.size _start, . - _start

	.section .init_array, "aw", @init_array
	.balign 8
	.quad _init

	.section .fini_array, "aw", @fini_array
	.balign 8
	.quad _fini

	.section .note.GNU-stack, "", %progbits
