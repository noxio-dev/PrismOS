# xinput — les bibliothèques d'entrée de l'étape 9 Xorg

```
ports/xinput/
├── build.sh                                  fetch → libevdev → mtdev → verify → test
├── patches/libevdev-1.13.6-prismos.patch     meson.build : include/linux/<system>/ → linux sous prismos
├── evdevtest/evdevtest.c                     la preuve in-guest (libevdev + mtdev sur event0/event1)
└── README.md
```

Étape 9a de `docs/XORG.md` §3 : **`libevdev` 1.13.6** et **`mtdev` 1.1.7**,
les deux bibliothèques que `xf86-input-evdev` lie inconditionnellement
(`PKG_CHECK_MODULES(LIBEVDEV, [libevdev >= 0.4])` et `MTDEV`). Le driver
lui-même est un stage ultérieur de ce même port ; rien de ce stage-ci ne
va dans l'image.

## Usage

```
make xinput        # = sh ports/xinput/build.sh (fetch, les deux bibliothèques, verify, evdevtest)
```

Résultat : `build/xorg-native/sysroot` reçoit, pour chaque bibliothèque,
en-têtes + archive + DSO + `.pc` :

- `libevdev-1.0/libevdev/{libevdev,libevdev-uinput}.h`, `libevdev.a`,
  `libevdev.so.2.3.0` (SONAME `libevdev.so.2`), `libevdev.pc`
- `mtdev.h`, `mtdev.a`, `libmtdev.so.1.0.0` (SONAME `libmtdev.so.1`), `mtdev.pc`

Les deux modèles sont construits (`-Ddefault_library=both` côté meson,
`--enable-shared --enable-static` côté autotools) : le futur
`evdev_drv.so` liera les DSO par `DT_NEEDED` (comme `modesetting_drv.so`
lie `libdrm.so.2`), `evdevtest` lie les archives.

## Pourquoi un patch pour libevdev

Son `meson.build` génère `event-names.h` depuis
`include/linux/<host_machine.system()>/input.h` : le cross-file déclare
`system = 'prismos'` et il n'y a pas d'arbre `prismos/` dans le tarball.
Le patch replie sur l'arbre `linux/`, le format filaire que le noyau
PrismOS implémente (`sys/kern/src/input/mod.rs`). Deux autres points
surveillés au premier build : `cc.find_library('m'/'rt')` à travers
`prism-cc` (les `.a` vides du sysroot mlibc doivent suffire) et le
`-Wl,--version-script` du DSO, que `prism-cc` passe tel quel à `ld`.

mtdev n'a pas de patch : `make` construit ses programmes de test
(`mtdev-test` installé puis retiré du sysroot). Au runtime il ne fait
que `EVIOCGBIT(EV_ABS)` — zéro sur event0/event1 — et saute les
`EVIOCGABS`/`EVIOCGMTSLOTS` ; `mtdev_open` réussit donc inertement,
ce que `evdevtest` vérifie.

## Test

`evdevtest` (stage `test`, PIE statique) ouvre un device, monte
libevdev dessus, l'attrape (`EVIOCGRAB`), alimente mtdev et compte.
La preuve complète sous PrismOS, avec injection d'événements par le
moniteur QEMU (`sendkey`, `mouse_move`) :

```
python3 tests/xinput_test.py build/xinput-out/evdevtest
```

Le script reconstruit une image de test (copie en dur de `build/root` +
`evdevtest` dans `/usr/bin` + `mkimage.py`), boote en série, se logue,
et exécute le test sur `event0` puis `event1`. Manuellement :
`evdevtest /dev/input/event0 10` puis bouger la souris / taper des
touches pendant le timeout.
