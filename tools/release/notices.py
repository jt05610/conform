#!/usr/bin/env python3
"""Collect the licence texts of the linked code; fail on a missing or non-permissive licence."""
import re
import shutil
import sys
import tomllib
from pathlib import Path

PERMISSIVE = {"0BSD", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-2-Clause", "BSD-3-Clause",
              "BSL-1.0", "ISC", "MIT", "Unicode-3.0", "Unlicense", "Zlib"}
TEXTS = {"Apache-2.0": "apache license", "MIT": "permission is hereby granted, free of charge",
         "BSD": "redistribution and use in source and binary forms", "Zlib": "this software is provided 'as-is'"}
COPYLEFT = re.compile("general public license|mozilla public license|eclipse public license")


def allowed(expression):
    """An SPDX expression is allowed if every AND clause offers a permissive licence."""
    return all(
        any(choice.strip(" ()") in PERMISSIVE for choice in re.split(r" OR |/", clause))
        for clause in expression.split(" AND ")
    )


def is_licence(path):
    return re.match("(?i)(licen[cs]e|copying|unlicense)", path.name) is not None


def notice_files(root, packages):
    """The notice files of the repository at root, linked from these packages."""
    dirs = {root}
    for package in packages:
        parts = Path(package).parts
        dirs.update(root.joinpath(*parts[:i + 1]) for i in range(len(parts)))
    return sorted(
        p for d in dirs for p in d.iterdir()
        if p.is_file() and re.match("(?i)(licen[cs]e|copying|copyright|notice|patents|unlicense)", p.name)
    )


def crate(root):
    """The [package] table of a Rust crate; None for other code."""
    manifest = root / "Cargo.toml"
    return tomllib.loads(manifest.read_text())["package"] if manifest.is_file() else None


def licence_of(package, files):
    """The licence of a component, from its manifest if it is a crate, else from its texts."""
    if package is not None:
        name = package.get("license", "")
        if not allowed(name):
            raise ValueError(f"licence not allowed: {name!r}")
        return name
    names = set()
    for path in filter(is_licence, files):
        text = " ".join(path.read_text(errors="replace").lower().split())
        found = {name for name, words in TEXTS.items() if words in text}
        if not found or COPYLEFT.search(text):
            raise ValueError(f"licence not recognised as permissive: {path.name}")
        names |= found
    return " AND ".join(sorted(names))


def notices(linked, kept, locked):
    """linked maps a component name to its repository root and linked packages; kept maps a crate
    to the licence file we keep for it; locked holds every crate of the lock file."""
    files = {name: notice_files(root, packages) for name, (root, packages) in linked.items()}
    crates = {name: crate(root) for name, (root, _) in linked.items()}
    # A crate without a text takes that of a crate from the same repository under the same licence.
    donors = {}
    for name, package in sorted(crates.items()):
        if package and "repository" in package and any(map(is_licence, files[name])):
            donors.setdefault((package["repository"], package.get("license")), name)
    index, texts = [], []
    errors = [f"licences/{name}.txt: not in Cargo.lock, delete it" for name in sorted(set(kept) - locked)]
    for name in sorted(linked):
        package = crates[name]
        shown = [(str(p.relative_to(linked[name][0])), p) for p in files[name]]
        donor = package and donors.get((package.get("repository"), package.get("license")))
        if any(map(is_licence, files[name])) or donor:
            if name in kept:
                errors.append(f"licences/{name}.txt: the build has this crate's text, delete it")
        elif name in kept:
            shown.append((kept[name].name, kept[name]))
        if not any(map(is_licence, files[name])):
            if donor:
                shown += [(f"{p.name}, from {donor}", p) for p in files[donor] if is_licence(p)]
            elif name not in kept:
                errors.append(f"{name}: no licence text")
                continue
        try:
            index.append(f"{name}: {licence_of(package, files[name])}\n")
        except ValueError as error:
            errors.append(f"{name}: {error}")
        for label, path in shown:
            texts.append(f"\n{'=' * 72}\n{name}: {label}\n\n{path.read_text(errors='replace')}")
    if errors:
        raise ValueError("\n".join(errors))
    return "Third-party code in these programs, and its licences.\n\n" + "".join(index + texts)


def main():
    out, rust_out, go_root, rust_root, lock, *rest = sys.argv[1:]
    dirs = [a for a in rest if "|" in a]
    kept = {Path(a).stem: Path(a) for a in rest if "|" not in a}
    locked = {f"{p['name']}-{p['version']}" for p in tomllib.loads(Path(lock).read_text())["package"]}
    linked = {"Go standard library": (Path(go_root), set())}
    for entry in dirs:
        root, package = entry.split("|")
        name = re.sub(r"^.*(go_deps\+|crates__)|\+$", "", Path(root).name)
        linked.setdefault(name, (Path(root), set()))[1].add(package)
    try:
        Path(out).write_text(notices(linked, kept, locked))
    except ValueError as error:
        sys.exit(str(error))
    shutil.copyfile(Path(rust_root) / "share/doc/rust/COPYRIGHT-library.html", rust_out)


if __name__ == "__main__":
    main()
