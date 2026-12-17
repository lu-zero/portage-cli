#!/usr/bin/env python3
"""Stage the pages site/SUMMARY.in.md lists from docs/ into target/site-src for guidebook.

Bare `- path.md` lines get the page's first heading as their title; `<!-- cli -->` expands to the generated command
reference under docs/user/cli, where `x.md` lists its subcommands in `x/`. Links to files left out point at GitHub.
"""

import pathlib
import posixpath
import re
import shutil
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
DOCS = ROOT / "docs"
OUT = ROOT / "target" / "site-src"
LINK = re.compile(r"(\]\()([^)\s]+)(\))")
IMAGES = ("*.svg", "*.png")


def title(page: pathlib.Path) -> str:
    for line in page.read_text(encoding="utf-8").splitlines():
        if line.startswith("# "):
            return line[2:].strip()
    sys.exit(f"{page}: no '# ' heading to use as its title")


def entry(page: pathlib.Path, depth: int) -> str:
    return f"{'  ' * depth}* [{title(page)}]({page.relative_to(DOCS).as_posix()})"


def cli_tree(page: pathlib.Path, depth: int) -> list[str]:
    lines = [entry(page, depth)]
    children = page.parent if page.name == "index.md" else page.with_suffix("")
    if children.is_dir():
        for child in sorted(children.glob("*.md")):
            if child != page:
                lines += cli_tree(child, depth + 1)
    return lines


def summary() -> str:
    out = []
    for line in (ROOT / "site" / "SUMMARY.in.md").read_text(encoding="utf-8").splitlines():
        bare = re.fullmatch(r"(\s*)- (\S+\.md)", line)
        if bare:
            out.append(entry(DOCS / bare.group(2), len(bare.group(1)) // 2))
        elif line.strip() == "<!-- cli -->":
            out += cli_tree(DOCS / "user" / "cli" / "index.md", 0)
        else:
            out.append(line)
    return "\n".join(out) + "\n"


def rewrite(text: str, page: str, staged: set[str], blob: str, tree: str) -> str:
    here = posixpath.dirname(page)

    def fix(m: re.Match) -> str:
        target = m.group(2)
        if re.match(r"^[a-z][a-z0-9+.-]*:|^#|^/", target):
            return m.group(0)
        path, _, anchor = target.partition("#")
        resolved = posixpath.normpath(posixpath.join(here, path))
        if resolved in staged:
            return m.group(0)
        repo_path = posixpath.normpath(posixpath.join("docs", resolved))
        base = tree if (ROOT / repo_path).is_dir() else blob
        return f"{m.group(1)}{base}{repo_path}{'#' + anchor if anchor else ''}{m.group(3)}"

    return LINK.sub(fix, text)


def main() -> None:
    # Links to files left out of the site point at this ref.
    ref = sys.argv[1] if len(sys.argv) > 1 else "master"
    blob = f"https://github.com/lu-zero/portage-cli/blob/{ref}/"
    tree = f"https://github.com/lu-zero/portage-cli/tree/{ref}/"
    index = summary()
    pages = re.findall(r"\]\(([^)]+\.md)\)", index)
    images = [p.relative_to(DOCS).as_posix() for pattern in IMAGES for p in DOCS.rglob(pattern)]
    staged = set(pages) | set(images)
    shutil.rmtree(OUT, ignore_errors=True)
    for rel in sorted(staged):
        dest = OUT / rel
        dest.parent.mkdir(parents=True, exist_ok=True)
        if rel.endswith(".md"):
            text = (DOCS / rel).read_text(encoding="utf-8")
            dest.write_text(rewrite(text, rel, staged, blob, tree), encoding="utf-8")
        else:
            shutil.copyfile(DOCS / rel, dest)
    (OUT / "SUMMARY.md").write_text(index, encoding="utf-8")
    shutil.copyfile(ROOT / "site" / "book.json", OUT / "book.json")
    shutil.copytree(ROOT / "site" / "styles", OUT / "styles", dirs_exist_ok=True)
    shutil.copytree(ROOT / "site" / "scripts", OUT / "scripts", dirs_exist_ok=True)


if __name__ == "__main__":
    main()
