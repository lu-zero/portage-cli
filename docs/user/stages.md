# Building stages

`em` builds a Gentoo system into an empty directory in three steps, as catalyst does: a toolchain, then
stage1, then stage3. Each step installs into `--root`.

| Step | Command | Builds |
|---|---|---|
| toolchain | `em toolchain --root R --setup` | a compiler and libc: baselayout, headers, python, perl, binutils, glibc, gcc |
| stage1 | `em stages --root R --stage1` | baselayout, then the profile's `packages.build` |
| stage3 | `em stages --root R --stage3` | `@system`, rebuilt from scratch |

There is no stage2: the toolchain is built fresh, as `crossdev` builds it, rather than rebuilt inside the
stage. There is no stage4 either; a stage4 needs a way to describe package sets and USE that `em` does not
have yet.

## Native

```bash
em toolchain --root /var/tmp/stage --setup --jobs 8
em stages --root /var/tmp/stage --stage1 -p        # check the plan first
em stages --root /var/tmp/stage --stage1 --stage3 --jobs 8
```

- **stage1** builds baselayout with `USE=build` and no dependencies, then `packages.build` with
  `USE="-* build"` plus the profile's `BOOTSTRAP_USE`. With every flag off, some `REQUIRED_USE` cannot hold,
  so `em` turns on the ebuild's default flags where needed.
- **stage3** rebuilds `@system` with `-e -uD --with-bdeps y`. It sets no USE: the root's profile,
  `make.conf` and `package.use` decide, so write those before this step. For a lean stage3, for example:
  `echo 'USE="-* bindist"' >> /var/tmp/stage/etc/portage/make.conf`.
- Both steps keep binary packages in `PKGDIR`, as if `-b` were given.

When a step stops with a list of needed USE changes, re-run it with `--autounmask-write` or fix the
configuration, as with emerge.

## Where a stage may go

`em stages` refuses `/`. Under `--prefix P` it also needs a separate `--root`, so a stage does not land in
the overlay itself:

```bash
em setup --prefix ~/xp
em toolchain --prefix ~/xp --setup
em stages --prefix ~/xp --root /var/tmp/stage --stage1
```

A `--local` prefix may be built into directly. Its empty VDB first needs the host's build tools listed in
`package.provided`; without them the toolchain hits a dependency cycle. On a Gentoo host, `--prefix` avoids
that.

## Cross

For another architecture the toolchain is `em crossdev --setup`, and the stages take `--target`:

```bash
T=riscv64-unknown-linux-gnu
em crossdev --target "$T" --setup --jobs 8
em stages --target "$T" --root /var/tmp/rv-stage --stage1 --jobs 8
em stages --target "$T" --root /var/tmp/rv-stage --stage3 --jobs 8
```

Do not run `em setup --target T` before `em crossdev --setup`: it would write the host's keywords into the
target's configuration. [Cross-compiling](crossdev.md) has the rest.

## Privileges and parallelism

Without root, `--privilege auto` fakes file ownership with `pseudoroot`; `hakoniwa` uses a user namespace and
`sudo` runs as real root. `--jobs` builds several packages at once and `--load-average` holds new ones back
under load. `MAKEOPTS` still sets the parallelism inside each build.

To try all of this in a throwaway system, see the sandbox recipe in
[Testing](../design/testing.md#a-sandbox-from-crossdev-stages).
