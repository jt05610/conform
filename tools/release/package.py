#!/usr/bin/env python3
"""Package already-built Conform binaries."""
import argparse
import hashlib
import io
import re
import tarfile
from pathlib import Path

LICENSE = Path(__file__).resolve().parents[2] / "LICENSE"
NOTICE = LICENSE.with_name("NOTICE")


def validate_version(version):
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?", version):
        raise ValueError("version must be a release version")
    return version


def package(version, platform, conform, celcheck, out, protoc_bin=None, proto_roots=(), notices=()):
    validate_version(version)
    if not re.fullmatch(r"[A-Za-z0-9]+(?:_[A-Za-z0-9]+)*", platform):
        raise ValueError("invalid platform tag")
    for required in (LICENSE, NOTICE):
        if not required.is_file():
            raise ValueError(f"required licence file missing: {required}")
    files = {
        "LICENSE": (LICENSE.read_bytes(), 0o644),
        "NOTICE": (NOTICE.read_bytes(), 0o644),
        "bin/conform": (Path(conform).read_bytes(), 0o755),
        "bin/celcheck": (Path(celcheck).read_bytes(), 0o755),
        "README.txt": (b"Add bin/ to PATH.\n", 0o644),
    }
    for path in map(Path, notices):
        files[f"licenses/{path.name}"] = (path.read_bytes(), 0o644)
    if protoc_bin is not None:
        files["bin/protoc"] = (Path(protoc_bin).read_bytes(), 0o755)
    for root in proto_roots:
        root = Path(root)
        if not root.is_dir():
            raise ValueError(f"proto root is not a directory: {root}")
        resolved_root = root.resolve()
        for path in sorted(p for p in root.rglob("*") if p.suffix == ".proto" or p.name == "LICENSE"):
            if not path.is_file():
                continue
            rel = path.relative_to(root)
            if ".." in rel.parts or not path.resolve().is_relative_to(resolved_root):
                raise ValueError(f"unsafe proto path: {path}")
            name = f"proto/{rel.as_posix()}"
            if name in files:
                raise ValueError(f"duplicate proto path: {name}")
            files[name] = (path.read_bytes(), 0o644)
    sums = "".join(f"{hashlib.sha256(data).hexdigest()}  {name}\n" for name, (data, _) in sorted(files.items()))
    files["SHA256SUMS"] = (sums.encode(), 0o644)
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    with tarfile.open(out / f"conform-{version}-{platform}.tar.gz", "w:gz") as archive:
        for name, (data, mode) in sorted(files.items()):
            info = tarfile.TarInfo(name)
            info.size, info.mode, info.mtime = len(data), mode, 0
            archive.addfile(info, io.BytesIO(data))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True)
    parser.add_argument("--platform-tag", required=True)
    parser.add_argument("--conform-bin", required=True)
    parser.add_argument("--celcheck-bin", required=True)
    parser.add_argument("--out-dir", required=True)
    parser.add_argument("--protoc-bin")
    parser.add_argument("--proto-root", action="append", default=[])
    parser.add_argument("--notice", action="append", default=[])
    args = parser.parse_args()
    try:
        package(args.version, args.platform_tag, args.conform_bin, args.celcheck_bin, args.out_dir, args.protoc_bin, args.proto_root, args.notice)
    except (ValueError, OSError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
