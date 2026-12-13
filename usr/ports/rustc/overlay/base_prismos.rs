use crate::spec::{Env, Os, RelroLevel, TargetOptions, cvs};

// PrismOS: an mlibc-based, POSIX-flavoured OS (ELF, PIE, ld.so, TLS).
pub(crate) fn opts() -> TargetOptions {
    TargetOptions {
        os: Os::Prismos,
        env: Env::Mlibc,
        dynamic_linking: true,
        executables: true,
        families: cvs!["unix"],
        has_rpath: false,
        position_independent_executables: true,
        relro_level: RelroLevel::Full,
        has_thread_local: true,
        crt_static_respected: true,
        ..Default::default()
    }
}
