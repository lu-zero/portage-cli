# The build environment

`em` runs a package's phases in an in-process [brush](https://github.com/reubeno/brush)
shell (`EbuildShell` in `portage-repo/src/build/shell.rs`). Two kinds of code
read its variables:

- `em`'s own builtins (`econf`, `emake`, the `do*` and `new*` helpers) read the
  shell's variable table directly, so whether a variable is exported does not
  matter to them;
- a real subprocess the ebuild starts, such as `bash "${FILESDIR}/gentoo.config"`,
  inherits only exported variables, as in bash.

## Everything sourced is exported

Portage builds the whole process environment of the ebuild's bash before it
starts, so every `make.conf` and profile value (`CHOST`, `ELIBC`,
`MULTILIB_ABIS`, …) reaches every subprocess, minus a short list of Portage's
own settings. `em` sources those files into a shell that is already running, so
they start as plain, unexported variables.

`EbuildShell::export_sourced_env` closes the gap: it sets the export flag on
every variable in the shell except bash's own (`is_bash_internal_var`:
`PIPESTATUS`, `BASH_*`, `LINENO`, `RANDOM` and the like). `apply_profile_env`
calls it after the profile and `make.conf` are sourced, and again after
`package.env`. The variables `em` computes per package (`CATEGORY`, `PF`, `S`,
`T`, `D`, `EBUILD_PHASE`, …) are exported by `init_build_env`.

A hand-kept list of variables to export missed whatever nobody had named yet.
`CHOST` was one: under a riscv64 `--target` build, `dev-libs/openssl`'s
`gentoo.config` saw no `CHOST`, guessed the build host's architecture, and the
build used the cross compiler with the wrong assembly target.

## Not done

- Portage's own filter list is not copied: it keeps Portage's internal
  settings out of the ebuild environment, and the brush shell does not carry
  them.
- `set -a` around the sourcing would do the same in bash, but brush's handling
  of it inside sourced scripts is unverified. The sweep does not depend on it,
  and `export_sourced_env_reaches_a_real_subprocess` tests it.
