# ports/gcc-native -- phase 5.2

Cross-builds gcc 14.2.0's compiler proper (`cc1`, `cc1plus`, `collect2`,
`gcc`, `g++`, `cpp`) as PrismOS programs. See the header of `build.sh`.

    make cxx binutils      # prerequisites (real cross gcc, static libstdc++.a)
    make gccnative         # build/gcc-native-out
    make devtest           # QEMU: compile + run C and C++ on the target

Status: written, not yet built or run.
