#-
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The PrismOS sysdeps port (phase 3.2, step 2): sources, headers and the
# crt objects, wired the way mlibc's own ports are (sysdeps/demo is the
# skeleton this follows).  x86_64 only -- the architecture PrismOS runs.

sysdep_supported_options = {
        'posix': true,
        # The glibc-compat option (phase 4.1): the GNU extensions the ported
        # software parses its flags with -- getopt_long lives there (options/
        # glibc/generic/getopt.cpp, on top of the internal getopt the posix
        # option already builds), and error()/err() -- what binutils'
        # utilities report through.  The ABI is deliberately Linux-shaped
        # (the gcc patch's glibc-stdint.h / gnu-user.h); the option set
        # follows it now.  Found by the binutils port: the utilities call
        # getopt_long, mlibc answers it only with this option on.
        'glibc': true,
        # The linux option (phase 3.4): the busybox step.  mount(2) /
        # umount(2), statfs(2) and the mntent family live behind it
        # (options/linux/generic/{sys-mount,sys-statfs,mntent}.cpp), and
        # they are the calls the busybox `mount` / `df` applets parse their
        # flags through -- the sysdeps.hpp comment promised the tags "stay
        # raw through prism_raw.h until that option lands with the busybox
        # step"; this is that step.  The kernel serves the three syscalls
        # (48 / 55 / 56) already; the tags joined them.  The option also
        # needs the kernel UAPI headers mlibc's own sysdep-signatures
        # includes (<linux/capability.h>): the twenty-two-header closure
        # the port carries in ../linux-headers, passed as
        # -Dlinux_kernel_headers by the build scripts.
        'linux': true,
        # The BSD option rides along (managarm's own arrangement): the
        # linux option's utmp.cpp includes <utmp.h>, and that header lives
        # in options/bsd -- one option cannot build without the other.
        # The five files it adds (ether, pty, nameser constants, ...) all
        # speak through sysdep_or_enosys: what the kernel lacks stays
        # ENOSYS, the port's contract holds.
        'bsd': true,
}

# The kernel's ELF loader links statically, full stop: it refuses DT_JMPREL
# (sys/kern/src/user/elf.rs -- "PLT relocations (link statically)"), and an
# IFUNC's R_X86_64_IRELATIVE lands exactly there.  Turning mlibc's IFUNC
# support off makes the generic strcmp (string.cpp's alias of
# __mlibc_strcmp_default) build instead of the x86_64 resolver -- the port's
# contract, same rule as pthread_create and sockets: what the kernel lacks
# stays out.  Found by step 3's deeper check (a program that includes
# <signal.h> and calls strcmp): the step-2 hello world never hit either.
internal_conf.set10('MLIBC_IFUNCS_SUPPORTED', false)

prismos_include_dirs = [
        include_directories('include'),
]

rtld_include_dirs += prismos_include_dirs
libc_include_dirs += prismos_include_dirs

rtld_sources += files(
        'generic/sysdeps.cpp',
        'generic/syscall.cpp',
        'x86_64/signal.S',
)

libc_sources += files(
        'generic/entry.cpp',
        'generic/extra.cpp',
        'generic/sysdeps.cpp',
        'generic/syscall.cpp',
        'generic/thread.cpp',
        'x86_64/signal.S',
        'x86_64/thread_entry.S',
)

if not no_headers
        install_headers(
                'include/abi-bits/access.h',
                'include/abi-bits/aio.h',
                'include/abi-bits/auxv.h',
                'include/abi-bits/blkcnt_t.h',
                'include/abi-bits/blksize_t.h',
                'include/abi-bits/clockid_t.h',
                'include/abi-bits/clone-flags.h',
                'include/abi-bits/dev_t.h',
                'include/abi-bits/epoll.h',
                'include/abi-bits/errno.h',
                'include/abi-bits/fcntl.h',
                'include/abi-bits/fd_set.h',
                'include/abi-bits/fsblkcnt_t.h',
                'include/abi-bits/fsfilcnt_t.h',
                'include/abi-bits/gid_t.h',
                'include/abi-bits/in.h',
                'include/abi-bits/ino_t.h',
                'include/abi-bits/inotify.h',
                'include/abi-bits/ioctls.h',
                'include/abi-bits/ipc.h',
                'include/abi-bits/limits.h',
                'include/abi-bits/mode_t.h',
                'include/abi-bits/mqueue.h',
                'include/abi-bits/msg.h',
                'include/abi-bits/nlink_t.h',
                'include/abi-bits/packet.h',
                'include/abi-bits/pid_t.h',
                'include/abi-bits/poll.h',
                'include/abi-bits/ptrace.h',
                'include/abi-bits/random.h',
                'include/abi-bits/reboot.h',
                'include/abi-bits/resource.h',
                'include/abi-bits/rlim_t.h',
                'include/abi-bits/route.h',
                'include/abi-bits/sa_family_t.h',
                'include/abi-bits/sched_param.h',
                'include/abi-bits/seek-whence.h',
                'include/abi-bits/sem.h',
                'include/abi-bits/shm.h',
                'include/abi-bits/sig-limits.h',
                'include/abi-bits/sigevent.h',
                'include/abi-bits/signal.h',
                'include/abi-bits/sigset_t.h',
                'include/abi-bits/sigval.h',
                'include/abi-bits/sockaddr_storage.h',
                'include/abi-bits/socklen_t.h',
                'include/abi-bits/socket.h',
                'include/abi-bits/stat.h',
                'include/abi-bits/statfs.h',
                'include/abi-bits/statvfs.h',
                'include/abi-bits/statx.h',
                'include/abi-bits/suseconds_t.h',
                'include/abi-bits/termios.h',
                'include/abi-bits/time.h',
                'include/abi-bits/uid_t.h',
                'include/abi-bits/utmp-defines.h',
                'include/abi-bits/utmpx.h',
                'include/abi-bits/utsname.h',
                'include/abi-bits/vm-flags.h',
                'include/abi-bits/vt.h',
                'include/abi-bits/wait.h',
                'include/abi-bits/xattr.h',
                subdir: 'abi-bits',
                follow_symlinks: true
        )

        install_headers(
                'include/prismos/syscall.h',
                subdir: 'prismos',
        )

        install_headers(
                'include/sys/syscall.h',
                subdir: 'sys',
        )
endif

if not headers_only
        crt = custom_target('crt1',
                build_by_default: true,
                command: c_compiler.cmd_array() + ['-c', '-o', '@OUTPUT@', '@INPUT@'],
                input: 'x86_64/crt-src/crt1.S',
                output: 'crt1.o',
                install: true,
                install_dir: get_option('libdir')
        )

        custom_target('Scrt1',
                build_by_default: true,
                command: c_compiler.cmd_array() + ['-c', '-o', '@OUTPUT@', '@INPUT@'],
                input: 'x86_64/crt-src/Scrt1.S',
                output: 'Scrt1.o',
                install: true,
                install_dir: get_option('libdir')
        )

        custom_target('crti',
                build_by_default: true,
                command: c_compiler.cmd_array() + ['-c', '-o', '@OUTPUT@', '@INPUT@'],
                input: 'x86_64/crt-src/crti.S',
                output: 'crti.o',
                install: true,
                install_dir: get_option('libdir')
        )

        custom_target('crtn',
                build_by_default: true,
                command: c_compiler.cmd_array() + ['-c', '-o', '@OUTPUT@', '@INPUT@'],
                input: 'x86_64/crt-src/crtn.S',
                output: 'crtn.o',
                install: true,
                install_dir: get_option('libdir')
        )
endif
