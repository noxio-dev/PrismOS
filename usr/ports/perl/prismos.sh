# Perl's hints for PrismOS (hints/prismos.sh), read by its Configure.
# Everything is in mlibc's libc.so.
libs=' '
usenm='undef'
usemymalloc='n'
cc='gcc'
ld='gcc'
# killpg, utimes and others are declared for _GNU_SOURCE only
ccflags="$ccflags -D_GNU_SOURCE"
