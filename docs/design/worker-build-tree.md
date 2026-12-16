# The build worker split

An unprivileged source build runs in two processes, so the privilege backend's
cost stays off the compile (`PhaseGroup` in `portage-cli/src/ebuild/mod.rs`):

- **`Compile`**, the parent, runs `pretend` through `test` with no fake or real
  root.
- **`Install`**, a hidden `em __worker` child, runs `install` and `qmerge` under
  the active privilege backend (pseudoroot, sudo, hakoniwa…), because only
  these need `chown`, device nodes or `setuid`.

Real root and hakoniwa run every phase in one process (`PhaseGroup::Full`).

Two kinds of state cross from `Compile` to `Install`: shell variables, dumped to
`worker-env` with `declare -p` (functions excluded), and the build tree on disk.

## Which directories survive

PMS gives a build several directories with different lifetimes:

| Directory | Variable | Lifetime |
|---|---|---|
| `work/` | `WORKDIR`, `S` | the whole build |
| `temp/` | `T` | the whole build: "for arbitrary use by the ebuild and eclasses" |
| `image/` | `D` | filled from scratch by each `src_install` |
| `homedir/` | `HOME` | usually one phase |

So the `Install` worker wipes only `image/` and `homedir/` before it starts
(`PhaseGroup::clean_subs`); every other group starts from an empty tree.

`T` must survive the split. `app-crypt/gnupg` copies its systemd units into
`${T}` in `src_prepare` and installs them from there in `src_install`; wiping
`temp/` at the start of the worker made that `doins` fail on a file the same
build had just written. `D` must not survive: a file left by an earlier
`src_install` would end up in the new merge.
