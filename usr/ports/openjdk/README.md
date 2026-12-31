# OpenJDK 17

The whole JDK for PrismOS: HotSpot with its two compilers (C1 and C2), `javac`,
AWT and Swing on X11.

```
make prkgimage        # the X libraries come from the packages
make openjdk          # on Linux: build/openjdk/out
make javatest         # javac, threads, collectors, files, network and a window, in QEMU
make selfjdktest      # PrismOS builds the JDK with that one (hours)
```

Java is written in Java: a JDK needs a JDK. The first one is compiled on Linux by
Temurin's; the one of the package `openjdk17` is compiled on PrismOS.

## Files

- `build.sh`: the stages `fetch patch configure compile install`, the same on both
  systems
- `tools.sh`: `autoconf`, `zip` and `file`, which OpenJDK's `configure` asks for
- `prism-c++`, `prism-cc`: PrismOS's gcc for this build; `include/` has the headers
  that the C library lacks (`iconv.h` is the one of `usr/ports/glib`)
- `prismos.patch`: the changes to OpenJDK

## What the patch changes

PrismOS passes for a Linux with musl. Where it differs:

- `O_RDONLY` is 1, and some files were opened with a literal 0
- there are no real-time signals: the one that wakes a blocked thread is `SIGSTKFLT`
- a futex may return `ETIMEDOUT` without a timeout having been asked for
- `statx`, `dlvsym` and `pthread_getcpuclockid` are not used

## Missing

- sound (`libjsound`): PrismOS has no audio driver
- the ZGC collector; Serial, Parallel, G1 and Shenandoah are there
- a program sees one processor, so the JVM picks the Serial collector by itself
