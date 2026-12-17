<!-- @generated from em's command line; do not edit -->
# em atom

Parse package atoms and print them normalized

**Effect:** read-only.

## Usage

```
em atom [OPTIONS] <ATOMS>...
```

## Arguments

* `<ATOMS>...` — Atoms to parse and print normalized

## Options

* `-h, --help` — Print help (see a summary with '-h')

## Global options

* `--color <WHEN>` — When to colour the output \[default: auto\]
  * `auto`: Colour when stdout is a terminal.
  * `always`: Always colour.
  * `never`: Never colour.

## Examples

```
$ em atom >=dev-lang/python-3.10
```
