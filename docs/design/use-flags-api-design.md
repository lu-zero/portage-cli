# Resolving profile USE

How `portage-repo` turns a profile stack, `make.conf` and the environment into
USE, for the two consumers that need it: the solver, which needs flag values,
and ebuild execution, which also needs the `use` builtins to answer.

## Two steps

`ProfileStack::use_flags` (in `portage-repo/src/build/profile.rs`) evaluates:

1. each profile's `make.defaults`, one layer at a time (`profile_env`);
2. each extra configuration source, a `ConfSource::File` such as
   `/etc/portage/make.conf` or a `ConfSource::Str` of conf-layer text;
3. `USE`, `USE_EXPAND` and `USE_EXPAND_UNPREFIXED` from the process
   environment;
4. `use.force`, then `use.mask`.

It runs through an `EbuildShell`, because the files are bash, and changes that
shell's variables as it goes; it does not set the shell's own flag set.
`configure_shell` calls it and then sets that flag set, so `use`, `usev` and
`usex` work during the phases. The solver calls only the first.

## What it returns

`ResolvedUse` holds:

- `enabled`, a `UseFlags`: the flags on when no package is folded, after every
  layer and force and mask;
- the layers themselves as `UseToken` lists: `defaults` (everything below and in
  the profiles), `conf` (`make.conf` and the extra sources), `env`, and
  `profile_defaults` per `make.defaults` file.

The layers stay apart because the fold is per package and ordered: a `-*` in one
layer clears only the layers below it, and `package.use` sits between `conf` and
`env`. [USE stacking](./architecture.md#use-stacking) describes the fold, which
`portage-resolve` runs per package.

`UseFlags` holds interned flag names only, with no `USE_EXPAND` grouping; the
display reads `USE_EXPAND` from the shell to group `python_targets_python3_14`
under `PYTHON_TARGETS`.
