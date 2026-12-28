#!/bin/sh
# gcc-specs.sh <cross gcc> <root> -- what PrismOS's own gcc needs to link, in
# the root of an image (the Makefile's root, usr/ports/toolchain/devroot.sh).
#
# gcc reads a `specs` file from its library directory; a section in it
# REPLACES the built-in one:
#   *libgcc:     the cross gcc's, which links -lgcc_s: the native driver's own
#                links no unwinder for a C++ program (undefined _Unwind_*).
#                Only this section: the whole dump would bring the cross
#                driver's startfile choice, crt1.o, over the native Scrt1.o.
#   *self_spec:  -static means -static-pie.  The kernel loads no program linked
#                at gcc's fixed address, 0x400000.  -static -no-pie keeps it.
# -static-pie starts with rcrt1.o, made here from rcrt1.S.
set -e
CC=$1 ROOT=$2
VER=$("$CC" -dumpversion)
SPECS=$ROOT/usr/lib/gcc/x86_64-prismos/$VER/specs
{
	"$CC" -dumpspecs | awk 'BEGIN { RS = ""; ORS = "\n\n" } /^\*libgcc:\n/ { print }'
	printf '*self_spec:\n%s\n\n' '%{static:%{!shared:%{!r:%{!no-pie:%<static -static-pie}}}}'
} > "$SPECS"
grep -q -e '-lgcc_s' "$SPECS" || {
	echo "gcc-specs: no *libgcc section linking -lgcc_s in the cross gcc's specs (the cross driver was built without the shared libgcc)" >&2
	exit 1
}
"$CC" -c -o "$ROOT/usr/lib/rcrt1.o" "$(dirname "$0")/rcrt1.S"
