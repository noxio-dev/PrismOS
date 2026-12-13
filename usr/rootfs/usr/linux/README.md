# /usr/linux -- the Linux system's root

This directory is where the whole Linux system lives: the file tree a
Linux userland expects (`bin/`, `lib64/`, `etc/`, ...) is placed under
it, and the Linux compatibility layer treats THIS directory as the `/`
a Linux process means when it says "/".

- A Linux program started from PrismOS's shell, say `/usr/linux/bin/ls`,
  runs with this directory as its root: the interpreter path its ELF
  carries (`/lib64/ld-linux-x86-64.so.2`) is looked up here
  (`/usr/linux/lib64/ld-linux-x86-64.so.2`), the path it sees for itself
  (AT_EXECFN) is `/bin/ls`, and its working directory stays inside.
- PrismOS's own programs never walk this tree by accident: the two
  environments are separate, and only the Linux layer's path namespace
  (sys/kern/src/linux/fs/path.rs) crosses between them.

Drop the Linux system's files here (or copy them into the built image at
`/usr/linux/`), nothing else is needed: the kernel resolves the rest.
