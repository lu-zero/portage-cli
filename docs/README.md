# Overview

`em` is a Rust reimplementation of Gentoo's Portage package manager: one binary that does what `emerge`, `equery`, `euse`
and their companions do, keeping their behaviour and conventions.

## Speed

![Wall clock: em with pubgrub and with resolvo against emerge](img/performance.svg)

`em -p` against `emerge -p` with both of `em`'s resolvers, and `em -s` against `emerge -s`, on an AmpereOne server pinned
to one NUMA node: medians of seven interleaved runs, December 2026. [Dependency resolver](design/dep-resolver.md#two-resolvers)
has the method and the plan sizes.

## What it replaces

![Which em command takes the place of each Gentoo tool](img/ecosystem.svg)

[Applets](user/applets.md) has what each command covers and what it still lacks.

## Where next

- [Introduction](user/intro.md): installing `em` and the common workflows.
- [Commands](user/cli/index.md): every command and option, generated from `em`'s own command line.
- [Architecture](design/architecture.md): how `em` resolves, plans and merges.

The source is on [GitHub](https://github.com/lu-zero/portage-cli).
