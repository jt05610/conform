import hashlib
import io
import os
import re
import tomllib
import shutil
import subprocess
import tarfile
import tempfile
import time
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

import notices
import package


class Fixtures(unittest.TestCase):
    def setUp(self):
        self.licence_dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.licence_dir.cleanup)
        licence = Path(self.licence_dir.name) / "LICENSE"
        licence.write_text("test licence")
        notice = licence.with_name("NOTICE")
        notice.write_text("test notice")
        for name, path in (("LICENSE", licence), ("NOTICE", notice)):
            patcher = patch.object(package, name, path)
            patcher.start()
            self.addCleanup(patcher.stop)

    def install_env(self, root):
        env = dict(os.environ)
        for key in ("CONFORM_VERSION", "CONFORM_REPO", "CONFORM_SKIP_LEAN"):
            env.pop(key, None)
        return dict(env, HOME=str(root / "home"), CONFORM_PREFIX=str(root / "prefix"), CONFORM_BIN_DIR=str(root / "bin"))

    def platform_tag(self):
        import platform
        return {("Linux", "x86_64"): "linux_x86_64", ("Darwin", "arm64"): "macos_arm64"}[(platform.system(), platform.machine())]

    def restricted_path(self, root):
        path = root / "path"
        path.mkdir()
        for name in ("uname", "gzip", "rmdir", "sleep", "rm", "cp", "mkdir", "tar", "shasum", "sha256sum", "ln", "cat", "unzip", "mv", "chmod", "sed", "awk", "sort", "find", "basename", "dirname", "grep", "wc", "tr", "cut", "readlink", "sw_vers", "touch"):
            executable = shutil.which(name)
            if executable:
                (path / name).symlink_to(executable)
        return path

    def release_fixture(self, root, version="1.2.3", extra=False):
        binary = root / "binary"
        binary.write_text("#!/bin/sh\nexit 0\n")
        proto = root / "fixture-proto"
        proto.mkdir(exist_ok=True)
        if extra:
            (proto / "old.proto").write_text("old")
        else:
            (proto / "old.proto").unlink(missing_ok=True)
        dist = root / "release"
        dist.mkdir(exist_ok=True)
        for old in dist.glob("conform-*.tar.gz"):
            old.unlink()
        package.package(version, self.platform_tag(), binary, binary, dist, binary, [proto])
        archive = next(dist.glob("conform-*.tar.gz"))
        (dist / "SHA256SUMS").write_text(hashlib.sha256(archive.read_bytes()).hexdigest() + "  " + archive.name + "\n")
        return dist


class PackageTest(Fixtures):
    def build_archive_names(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "binary").write_text("binary")
            (root / "protos").mkdir()
            (root / "protos/a.proto").write_text("proto")
            binary = root / "binary"
            package.package("1.2.3", "linux_x86_64", binary, binary, root / "out", binary, [root / "protos"])
            with tarfile.open(root / "out/conform-1.2.3-linux_x86_64.tar.gz") as tar:
                return set(tar.getnames())

    def test_archive_holds_only_the_tools(self):
        names = self.build_archive_names()
        self.assertTrue({"LICENSE", "NOTICE"} <= names)
        self.assertFalse(any(n.endswith(".whl") for n in names))
        self.assertTrue({"bin", "proto", "SHA256SUMS"} <= {n.split("/")[0] for n in names})
        self.assertEqual({n for n in names if n.startswith("bin/")}, {"bin/conform", "bin/celcheck", "bin/protoc"})

    def test_macos_archive_name(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = root / "binary"
            binary.write_text("binary")
            package.package("1.2.3", "macos_arm64", binary, binary, root / "dist")
            self.assertTrue((root / "dist/conform-1.2.3-macos_arm64.tar.gz").exists())

    def test_archive_modes_and_checksums(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ("conform", "celcheck"):
                (root / name).write_bytes(name.encode())
            package.package("1.2.3", "linux_x86_64", root / "conform", root / "celcheck", root / "out")
            with tarfile.open(root / "out/conform-1.2.3-linux_x86_64.tar.gz") as tar:
                self.assertEqual(set(tar.getnames()), {"bin/conform", "bin/celcheck", "README.txt", "LICENSE", "NOTICE", "SHA256SUMS"})
                self.assertEqual(tar.getmember("bin/conform").mode, 0o755)
                for line in tar.extractfile("SHA256SUMS").read().decode().splitlines():
                    sha, name = line.split("  ")
                    self.assertEqual(sha, hashlib.sha256(tar.extractfile(name).read()).hexdigest())

    def test_packages_schema_licences(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = root / "tool"
            binary.write_text("tool")
            schema = root / "proto/buf/validate"
            schema.mkdir(parents=True)
            (schema / "validate.proto").write_text("schema")
            (schema / "LICENSE").write_text("schema licence")
            third_party = root / "THIRD_PARTY_NOTICES.txt"
            third_party.write_text("their licences")
            package.package("1.2.3", "linux_x86_64", binary, binary, root / "out", binary, [root / "proto"], [third_party])
            with tarfile.open(root / "out/conform-1.2.3-linux_x86_64.tar.gz") as tar:
                self.assertEqual(tar.extractfile("proto/buf/validate/validate.proto").read(), b"schema")
                self.assertEqual(tar.extractfile("proto/buf/validate/LICENSE").read(), b"schema licence")
                self.assertEqual(tar.extractfile("licenses/THIRD_PARTY_NOTICES.txt").read(), b"their licences")

    def test_notices_cover_what_is_linked(self):
        root = Path(os.environ["TEST_SRCDIR"]) / os.environ["TEST_WORKSPACE"] / "tools/release"
        index = (root / "THIRD_PARTY_NOTICES.txt").read_text().split("=" * 72)[0]
        for name in ("Go standard library", "com_github_google_cel_go", "com_github_antlr4_go_antlr_v4",
                     "serde-", "clap_builder-", "protobuf", "abseil-cpp", "zlib"):
            self.assertRegex(index, rf"(?m)^{name}[^:]*: \S")
        self.assertNotIn("serde_derive", index)
        self.assertIn("Rust Standard Library", (root / "rust-standard-library.html").read_text())

    def test_notices_refuse_missing_and_copyleft_licences(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            linked = {"lib": (root, {"third_party/inner"})}
            (root / "third_party/inner").mkdir(parents=True)
            check = lambda: notices.notices(linked, {}, set())
            with self.assertRaisesRegex(ValueError, "lib: no licence text"):
                check()
            (root / "LICENSE").write_text("Permission is hereby granted, free of charge, to any person")
            (root / "third_party/inner/NOTICE").write_text("inner notice")
            self.assertRegex(check(), "(?s)lib: MIT.*inner notice")
            (root / "third_party/inner/LICENSE").write_text("GNU General Public License")
            with self.assertRaisesRegex(ValueError, "not recognised as permissive"):
                check()
            (root / "third_party/inner/LICENSE").unlink()
            (root / "Cargo.toml").write_text('[package]\nlicense = "GPL-3.0"\n')
            with self.assertRaisesRegex(ValueError, "not allowed"):
                check()
        self.assertTrue(notices.allowed("(MIT OR Apache-2.0) AND Unicode-3.0"))
        self.assertTrue(notices.allowed("Apache-2.0 / MIT"))
        self.assertFalse(notices.allowed("(MIT OR Apache-2.0) AND GPL-2.0"))
        self.assertFalse(notices.allowed(""))

    def test_notices_for_crates_without_a_text(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name, repository in (("main-1.0.0", "r"), ("bare-1.0.0", "r"), ("alone-1.0.0", "other")):
                (root / name).mkdir()
                (root / name / "Cargo.toml").write_text(f'[package]\nlicense = "MIT"\nrepository = "{repository}"\n')
            (root / "main-1.0.0/LICENSE").write_text("main text")
            linked = {name.name: (name, set()) for name in root.iterdir()}
            (root / "kept.txt").write_text("kept text")
            locked = set(linked) | {"elsewhere-1.0.0"}
            with self.assertRaisesRegex(ValueError, "alone-1.0.0: no licence text"):
                notices.notices(linked, {}, locked)
            kept = {"alone-1.0.0": root / "kept.txt", "elsewhere-1.0.0": root / "kept.txt"}
            out = notices.notices(linked, kept, locked)
            self.assertRegex(out, "(?s)alone-1.0.0: kept.txt.*kept text")
            self.assertIn("bare-1.0.0: LICENSE, from main-1.0.0", out)
            for stale in ("main-1.0.0", "bare-1.0.0"):
                with self.assertRaisesRegex(ValueError, f"{stale}.txt: the build has"):
                    notices.notices(linked, {**kept, stale: root / "kept.txt"}, locked)
            with self.assertRaisesRegex(ValueError, "gone-1.0.0.txt: not in Cargo.lock"):
                notices.notices(linked, {**kept, "gone-1.0.0": root / "kept.txt"}, locked)

    def test_versions_agree(self):
        root = Path(os.environ.get("TEST_SRCDIR", Path(__file__).resolve().parents[2].parent)) / os.environ.get("TEST_WORKSPACE", "_main")
        cargo = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["package"]["version"]
        module = re.search(r'module\(\s*name\s*=\s*"[^"]+",\s*version\s*=\s*"([^"]+)"', (root / "MODULE.bazel").read_text()).group(1)
        output = subprocess.check_output([str(root / "crates/conform-cli/conform"), "--version"], text=True).strip()
        self.assertEqual(module, cargo)
        self.assertEqual(output, f"conform {cargo}")

    def test_shipped_proto_imports_resolve(self):
        runfiles = Path(os.environ["TEST_SRCDIR"])
        root = runfiles / os.environ["TEST_WORKSPACE"]
        protobuf_roots = list(runfiles.glob("*protobuf*/src"))
        protoc_bins = list(runfiles.glob("*protobuf*/protoc"))
        self.assertEqual(len(protobuf_roots), 1)
        self.assertEqual(len(protoc_bins), 1)
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            binary = out / "binary"
            binary.write_text("binary")
            local_proto = out / "source-proto"
            local_protobuf = out / "source-protobuf"
            shutil.copytree(root / "proto", local_proto)
            shutil.copytree(protobuf_roots[0], local_protobuf)
            package.package("1.2.3", "linux_x86_64", binary, binary, out, protoc_bins[0], [local_proto, local_protobuf])
            unpacked = out / "unpacked"
            unpacked.mkdir()
            with tarfile.open(out / "conform-1.2.3-linux_x86_64.tar.gz") as archive:
                archive.extractall(unpacked, filter="data")
            protos = unpacked / "proto"
            self.assertTrue((protos / "buf/validate/validate.proto").is_file())
            self.assertTrue((protos / "google/protobuf/field_mask.proto").is_file())
            protoc = unpacked / "bin/protoc"
            def compile_proto(path):
                return subprocess.run(
                    [str(protoc), "-I", str(protos), "--descriptor_set_out", str(out / "model.pb"), str(path.relative_to(protos))],
                    cwd=protos, capture_output=True, text=True,
                )
            for path in sorted(protos.rglob("*.proto")):
                result = compile_proto(path)
                self.assertEqual(result.returncode, 0, f"{path}: {result.stderr}")
            (protos / "google/protobuf/field_mask.proto").unlink()
            result = compile_proto(protos / "buf/validate/validate.proto")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("field_mask.proto", result.stderr)

    def test_reproducible_checksums(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = root / "binary"
            binary.write_bytes(b"binary")
            results = []
            for year in (946684800, 1893456000):
                out = root / str(year)
                with patch("time.time", return_value=year):
                    package.package("1.2.3", "linux_x86_64", binary, binary, out)
                with tarfile.open(out / "conform-1.2.3-linux_x86_64.tar.gz") as tar:
                    results.append(tar.extractfile("SHA256SUMS").read())
            self.assertEqual(*results)

    def test_version_names(self):
        for value in ("0.5.0", "0.5.0-rc.1"):
            self.assertEqual(package.validate_version(value), value)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = root / "binary"
            binary.write_text("test")
            package.package("0.5.0-rc.1", "linux_x86_64", binary, binary, root / "out")
            self.assertTrue((root / "out/conform-0.5.0-rc.1-linux_x86_64.tar.gz").exists())
        for value in ("0.5", "../bad", "0.5.0-", "0.5.0+build"):
            with self.assertRaises(ValueError):
                package.validate_version(value)

    def test_linux_glibc_inspection(self):
        script = str(Path(__file__).with_name("check_linux.sh"))
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "binary"
            for names, ok in ((b"GLIBC_2.2.5 GLIBC_2.28", True), (b"GLIBC_2.29", False), (b"GLIBC_2.3 GLIBC_2.34", False),
                              (b"GLIBCXX_3.4.25 GLIBC_2.17", True), (b"GLIBCXX_3.4.26", False), (b"static", True)):
                binary.write_bytes(b"\x7fELF\0" + names.replace(b" ", b"\0") + b"\0")
                result = subprocess.run(["/bin/sh", script, str(binary)], capture_output=True, text=True)
                self.assertEqual(result.returncode == 0, ok, f"{names}: {result.stderr}")
            binary.write_text("#!/bin/sh\n")
            self.assertNotEqual(subprocess.run(["/bin/sh", script, str(binary)], capture_output=True).returncode, 0)

    def test_macos_minimum_inspection(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            path = self.restricted_path(root)
            tool = path / "otool"
            tool.write_text('#!/bin/sh\nprintf "cmd LC_BUILD_VERSION\\nminos %s\\n" "$MAC_MIN"\n')
            tool.chmod(0o755)
            script = str(Path(__file__).with_name("check_macos.sh"))
            for version, ok in (("14.0", True), ("13.2", True), ("14.1", False), ("15.0", False)):
                result = subprocess.run(["/bin/sh", script, "binary"], env=dict(os.environ, PATH=str(path), MAC_MIN=version), capture_output=True, text=True)
                self.assertEqual(result.returncode == 0, ok, result.stderr)

    def test_duplicate_proto_paths(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "bin").write_text("bin")
            for directory in (root / "one", root / "two"):
                directory.mkdir()
                (directory / "same.proto").write_text("proto")
            with self.assertRaisesRegex(ValueError, "duplicate proto path"):
                package.package("1.2.3", "linux_x86_64", root / "bin", root / "bin", root / "out", proto_roots=[root / "one", root / "two"])

    def test_missing_licence_or_notice_fails(self):
        for name in ("LICENSE", "NOTICE"):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as tmp, patch.object(package, name, Path(tmp) / "missing"):
                with self.assertRaisesRegex(ValueError, "required licence file missing"):
                    package.package("1.2.3", "linux_x86_64", "", "", tmp)

    def test_rejects_unsafe_names(self):
        with self.assertRaises(ValueError):
            package.package("../bad", "linux_x86_64", "", "", "")


class InstallerTest(Fixtures):
    shell = "/bin/sh"

    def test_offline_install(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ("conform", "celcheck"):
                (root / name).write_text("#!/bin/sh\nexit 0\n")
            tag = self.platform_tag()
            (root / "protoc").write_text("protoc")
            proto = root / "protos"
            (proto / "conform").mkdir(parents=True)
            (proto / "conform/options.proto").write_text("syntax = \"proto3\";")
            (proto / "google/protobuf").mkdir(parents=True)
            (proto / "google/protobuf/descriptor.proto").write_text("descriptor")
            package.package("1.2.3", tag, root / "conform", root / "celcheck", root / "dist", root / "protoc", [proto])
            lean_arch = {"linux_x86_64": "linux", "macos_arm64": "darwin_aarch64"}[tag]
            with zipfile.ZipFile(root / f"dist/lean-4.37.1-{lean_arch}.zip", "w") as archive:
                info = zipfile.ZipInfo(f"lean-4.37.1-{lean_arch}/bin/lean")
                info.external_attr = 0o100755 << 16
                archive.writestr(info, "#!/bin/sh\nexit 0\n")
            with tarfile.open(root / f"dist/conform-1.2.3-{tag}.tar.gz") as tar:
                names = set(tar.getnames())
                for name, mode in (("bin/protoc", 0o755), ("proto/conform/options.proto", 0o644), ("proto/google/protobuf/descriptor.proto", 0o644)):
                    self.assertIn(name, names)
                    self.assertEqual(tar.getmember(name).mode, mode)
                lines = tar.extractfile("SHA256SUMS").read().decode().splitlines()
                self.assertEqual({line.split("  ", 1)[1] for line in lines}, names - {"SHA256SUMS"})
                for line in lines:
                    sha, name = line.split("  ", 1)
                    self.assertEqual(sha, hashlib.sha256(tar.extractfile(name).read()).hexdigest())
            archive_path = root / f"dist/conform-1.2.3-{tag}.tar.gz"
            lean_path = root / f"dist/lean-4.37.1-{lean_arch}.zip"
            (root / "dist/SHA256SUMS").write_text("".join(
                hashlib.sha256(path.read_bytes()).hexdigest() + "  " + path.name + "\n"
                for path in (archive_path, lean_path)
            ))
            env = self.install_env(root)
            subprocess.run([self.shell, str(Path(__file__).with_name("install.sh")), "--from-dir", str(root / "dist")], env=env, check=True)
            self.assertTrue((root / "bin/conform").is_symlink())
            for name in ("celcheck", "protoc", "lean"):
                self.assertFalse((root / "bin" / name).exists())
            for name in ("conform", "celcheck", "protoc"):
                self.assertTrue((root / "prefix/bin" / name).exists())
            self.assertTrue((root / "prefix/lean/bin/lean").exists())
            self.assertEqual((root / "prefix/lean/.version").read_text().strip(), "v4.37.1")
            self.assertTrue((root / "prefix/proto/conform/options.proto").is_file())
            nolean_env = dict(env, CONFORM_PREFIX=str(root / "nolean-prefix"), CONFORM_BIN_DIR=str(root / "nolean-bin"))
            subprocess.run([self.shell, str(Path(__file__).with_name("install.sh")), "--no-lean", "--from-dir", str(root / "dist")], env=nolean_env, check=True)
            self.assertFalse((root / "nolean-bin/lean").exists())
            lean_inode = (root / "prefix/lean/bin/lean").stat().st_ino
            lean_path.unlink()
            subprocess.run([self.shell, str(Path(__file__).with_name("install.sh")), "--from-dir", str(root / "dist")], env=env, check=True, capture_output=True)
            self.assertEqual((root / "prefix/lean/bin/lean").stat().st_ino, lean_inode)
            lean_path.write_bytes(b"tampered")
            tampered_env = dict(env, CONFORM_PREFIX=str(root / "tampered-prefix"), CONFORM_BIN_DIR=str(root / "tampered-bin"))
            result = subprocess.run([self.shell, str(Path(__file__).with_name("install.sh")), "--from-dir", str(root / "dist")], env=tampered_env, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Checksum verification failed", result.stderr)
            self.assertFalse((root / "tampered-prefix").exists())
            lean_path.unlink()
            offline_env = dict(env, CONFORM_PREFIX=str(root / "offline-prefix"), CONFORM_BIN_DIR=str(root / "offline-bin"))
            result = subprocess.run([self.shell, str(Path(__file__).with_name("install.sh")), "--from-dir", str(root / "dist")], env=offline_env, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse((root / "offline-prefix").exists())

    def test_install_refuses_a_file_with_another_checksum(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = root / "input"
            binary.write_text("input")
            tag = self.platform_tag()
            dist = root / "dist"
            package.package("1.2.3", tag, binary, binary, dist)
            archive_path = dist / f"conform-1.2.3-{tag}.tar.gz"
            with tarfile.open(archive_path) as tar:
                members = [(member, tar.extractfile(member).read()) for member in tar.getmembers()]
            with tarfile.open(archive_path, "w:gz") as tar:
                for member, data in members:
                    if member.name == "bin/conform":
                        data = b"other"
                    tar.addfile(member, io.BytesIO(data))
            (dist / "SHA256SUMS").write_text(hashlib.sha256(archive_path.read_bytes()).hexdigest() + "  " + archive_path.name + "\n")
            result = subprocess.run([self.shell, str(Path(__file__).with_name("install.sh")), "--no-lean", "--from-dir", str(dist)], env=self.install_env(root), capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Checksum verification failed: bin/conform", result.stderr)
            self.assertFalse((root / "bin/conform").exists())
            self.assertFalse((root / "prefix").exists())

    def test_unsupported_platform(self):
        for system, machine in (("Darwin", "x86_64"), ("Linux", "aarch64")):
            with self.subTest(system=system, machine=machine), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                path = self.restricted_path(root)
                (path / "uname").unlink()
                (path / "uname").write_text(f'#!/bin/sh\ncase "$1" in -s) echo {system};; -m) echo {machine};; esac\n')
                (path / "uname").chmod(0o755)
                env = dict(self.install_env(root), PATH=str(path))
                result = subprocess.run([self.shell, str(Path(__file__).with_name("install.sh"))], env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, 1)
                self.assertIn("Linux/x86_64", result.stderr)
                self.assertIn("Darwin/arm64", result.stderr)
                self.assertFalse((root / "prefix").exists())

    def online_install(self, root, absent):
        binary = root / "input"
        binary.write_text("#!/bin/sh\nexit 0\n")
        tag = self.platform_tag()
        dist = root / "dist"
        package.package("1.2.3", tag, binary, binary, dist, binary)
        asset = f"conform-1.2.3-{tag}.tar.gz"
        (dist / "SHA256SUMS").write_text(hashlib.sha256((dist / asset).read_bytes()).hexdigest() + "  " + asset + "\n")
        lean_arch = {"linux_x86_64": "linux", "macos_arm64": "darwin_aarch64"}[tag]
        lean = dist / f"lean-4.37.1-{lean_arch}.zip"
        with zipfile.ZipFile(lean, "w") as archive:
            info = zipfile.ZipInfo(f"lean-4.37.1-{lean_arch}/bin/lean")
            info.external_attr = 0o100755 << 16
            archive.writestr(info, "#!/bin/sh\nexit 0\n")
        with (dist / "SHA256SUMS").open("a") as sums:
            sums.write(hashlib.sha256(lean.read_bytes()).hexdigest() + "  " + lean.name + "\n")
        path = self.restricted_path(root)
        if absent == "gh":
            python = shutil.which("python3")
            if python:
                (path / "python3").symlink_to(python)
        else:
            (path / "gh").write_text("#!/bin/sh\nexit 99\n")
            (path / "gh").chmod(0o755)
        self.assertFalse((path / absent).exists())
        self.assertFalse((path / "zstd").exists())
        curl = path / "curl"
        curl.write_text('#!/bin/sh\nwhile [ "$#" -gt 0 ]; do case "$1" in -o) out=$2; shift 2;; http*) url=$1; shift;; *) shift;; esac; done\nfile="${url##*/}"\nif [ -n "${out:-}" ]; then cp "$FAKE_DIST/$file" "$out"; else cat "$FAKE_DIST/$file"; fi\n')
        curl.chmod(0o755)
        env = dict(self.install_env(root), PATH=str(path), FAKE_DIST=str(dist))
        result = subprocess.run([self.shell, str(Path(__file__).with_name("install.sh"))], env=env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((root / "bin/conform").is_symlink())
        for name in ("celcheck", "protoc", "lean"):
            self.assertFalse((root / "bin" / name).exists())

    def test_install_without_gh(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.online_install(Path(tmp), "gh")

    def test_needs_no_python(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.online_install(Path(tmp), "python3")

    def test_truncated_script_never_installs(self):
        script = Path(__file__).with_name("install.sh").read_text().splitlines(keepends=True)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dist = self.release_fixture(root)
            snapshot = lambda: {p.relative_to(root): p.read_bytes() if p.is_file() else None for p in root.rglob("*")}
            before = snapshot()
            for count in range(1, len(script)):
                result = subprocess.run([self.shell, "-s", "--", "--no-lean", "--from-dir", str(dist)], input="".join(script[:count]), env=self.install_env(root), capture_output=True, text=True)
                self.assertFalse((root / "prefix").exists(), f"prefix created at line {count}: {result.stderr}")
                self.assertFalse((root / "bin/conform").exists(), f"link created at line {count}")
                self.assertEqual(snapshot(), before, f"files changed at line {count}")

    def test_reinstall_replaces_entire_owned_prefix(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dist = self.release_fixture(root, extra=True)
            cmd = [self.shell, str(Path(__file__).with_name("install.sh")), "--no-lean", "--from-dir", str(dist)]
            env = self.install_env(root)
            subprocess.run(cmd, env=env, check=True, capture_output=True)
            self.assertTrue((root / "prefix/proto/old.proto").exists())
            (root / "bin/conform").unlink()
            (root / "bin/conform").symlink_to("../prefix/bin/conform")
            self.release_fixture(root, version="1.2.4")
            result = subprocess.run(cmd, env=env, check=True, capture_output=True, text=True)
            self.assertFalse((root / "prefix/proto/old.proto").exists())
            self.assertTrue((root / "bin/conform").is_symlink())
            self.assertFalse((root / "bin/celcheck").exists())
            self.assertIn("1.2.4", result.stdout)
            self.assertIn(str(root / "prefix"), result.stdout)
            self.assertIn(f'export PATH="{root / "bin"}:$PATH"', result.stdout)
            env["PATH"] = str(root / "bin") + os.pathsep + env["PATH"]
            result = subprocess.run(cmd, env=env, check=True, capture_output=True, text=True)
            self.assertNotIn("export PATH=", result.stdout)

    def test_refuses_foreign_prefix_and_link(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dist = self.release_fixture(root)
            cmd = [self.shell, str(Path(__file__).with_name("install.sh")), "--no-lean", "--from-dir", str(dist)]
            env = self.install_env(root)
            (root / "prefix").mkdir()
            (root / "prefix/keep").write_text("mine")
            result = subprocess.run(cmd, env=env, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual((root / "prefix/keep").read_text(), "mine")
            shutil.rmtree(root / "prefix")
            (root / "bin").mkdir()
            (root / "bin/conform").write_text("mine")
            result = subprocess.run(cmd, env=env, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual((root / "bin/conform").read_text(), "mine")
            self.assertFalse((root / "prefix").exists())
            (root / "bin/conform").unlink()
            (root / "bin/conform").symlink_to(root / "binary")
            result = subprocess.run(cmd, env=env, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual((root / "bin/conform").resolve(), (root / "binary").resolve())
            self.assertFalse((root / "prefix").exists())

    def test_upgrade_failures_preserve_old_install(self):
        for failure in ("cp", "tar", "checksum", "space", "swap", "link"):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                dist = self.release_fixture(root, extra=True)
                cmd = [self.shell, str(Path(__file__).with_name("install.sh")), "--no-lean", "--from-dir", str(dist)]
                env = self.install_env(root)
                subprocess.run(cmd, env=env, check=True, capture_output=True)
                self.release_fixture(root, "1.2.4")
                if failure == "link":
                    (root / "bin/conform").unlink()
                    (root / "bin/conform").symlink_to("../prefix/bin/conform")
                path = self.restricted_path(root)
                (path / "curl").symlink_to(shutil.which("curl"))
                target = {"cp": "cp", "tar": "tar", "checksum": "shasum", "space": "mkdir", "swap": "mv", "link": "ln"}[failure]
                if failure == "checksum" and (path / "sha256sum").exists():
                    target = "sha256sum"
                real = str((path / target).resolve())
                (path / target).unlink()
                condition = {"cp": "true", "tar": "true", "checksum": "true", "space": 'case "$*" in */new*) true;; *) false;; esac', "swap": 'case "$*" in *.installing/new\\ *) true;; *) false;; esac', "link": "true"}[failure]
                (path / target).write_text(f'#!/bin/sh\nif {condition}; then exit 1; fi\nexec "{real}" "$@"\n')
                (path / target).chmod(0o755)
                result = subprocess.run(cmd, env=dict(env, PATH=str(path)), capture_output=True, text=True)
                self.assertNotEqual(result.returncode, 0, failure)
                self.assertTrue((root / "prefix/proto/old.proto").exists(), failure)
                self.assertEqual((root / "prefix/.conform-install").read_text().strip(), "1.2.3")
                subprocess.run([str(root / "bin/conform"), "--version"], check=True)

    def test_download_failure_preserves_old_install(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dist = self.release_fixture(root, extra=True)
            script = str(Path(__file__).with_name("install.sh"))
            env = self.install_env(root)
            subprocess.run([self.shell, script, "--no-lean", "--from-dir", str(dist)], env=env, check=True, capture_output=True)
            path = self.restricted_path(root)
            (path / "curl").write_text("#!/bin/sh\nexit 1\n")
            (path / "curl").chmod(0o755)
            result = subprocess.run([self.shell, script, "--no-lean"], env=dict(env, PATH=str(path)), capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertTrue((root / "prefix/proto/old.proto").exists())
            subprocess.run([str(root / "bin/conform"), "--version"], check=True)

    def test_signals_clean_staging_and_keep_old_install(self):
        for signal in ("HUP", "INT", "TERM"):
            with self.subTest(signal=signal), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                dist = self.release_fixture(root, extra=True)
                script = str(Path(__file__).with_name("install.sh"))
                cmd = [self.shell, script, "--no-lean", "--from-dir", str(dist)]
                env = self.install_env(root)
                subprocess.run(cmd, env=env, check=True, capture_output=True)
                path = self.restricted_path(root)
                (path / "curl").symlink_to(shutil.which("curl"))
                (path / "tar").unlink()
                (path / "tar").write_text(f"#!/bin/sh\nkill -{signal} $PPID\nexit 1\n")
                (path / "tar").chmod(0o755)
                result = subprocess.run(cmd, env=dict(env, PATH=str(path)), capture_output=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertTrue((root / "prefix/proto/old.proto").exists())
                self.assertFalse((root / "prefix.installing").exists())

    def test_missing_dependencies_are_all_named(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            path = root / "path"
            path.mkdir()
            (path / "uname").symlink_to(shutil.which("uname"))
            result = subprocess.run([self.shell, str(Path(__file__).with_name("install.sh"))], env=dict(self.install_env(root), PATH=str(path)), capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            for name in ("curl", "tar", "gzip", "unzip", "sha256"):
                self.assertIn(name, result.stderr)
            self.assertFalse((root / "prefix").exists())

    def make_lean(self, dist):
        arch = {"linux_x86_64": "linux", "macos_arm64": "darwin_aarch64"}[self.platform_tag()]
        path = dist / f"lean-4.37.1-{arch}.zip"
        with zipfile.ZipFile(path, "w") as archive:
            info = zipfile.ZipInfo(f"lean-4.37.1-{arch}/bin/lean")
            info.external_attr = 0o100755 << 16
            archive.writestr(info, "#!/bin/sh\nexit 0\n")
        with (dist / "SHA256SUMS").open("a") as sums:
            sums.write(hashlib.sha256(path.read_bytes()).hexdigest() + "  " + path.name + "\n")
        return path

    def test_says_what_it_downloads_and_shows_progress_on_a_terminal(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dist = self.release_fixture(root)
            lean = self.make_lean(dist)
            path = self.restricted_path(root)
            (path / "curl").write_text('#!/bin/sh\nprintf "%s\\n" "$*" >> "$ARGS"\nwhile [ "$#" -gt 0 ]; do case "$1" in -o) out=$2; shift;; http*) url=$1;; esac; shift; done\ncp "$FAKE_DIST/${url##*/}" "$out"\n')
            (path / "curl").chmod(0o755)
            for terminal in (False, True):
                env = dict(self.install_env(root), PATH=str(path), FAKE_DIST=str(dist), ARGS=str(root / f"args-{terminal}"))
                env["CONFORM_PREFIX"] += str(terminal)
                env["CONFORM_BIN_DIR"] += str(terminal)
                master, slave = os.openpty()
                try:
                    result = subprocess.run([self.shell, str(Path(__file__).with_name("install.sh"))], env=env, stdout=subprocess.PIPE, stderr=slave if terminal else subprocess.PIPE, text=True)
                finally:
                    os.close(slave)
                    os.close(master)
                self.assertEqual(result.returncode, 0, result.stderr)
                archive = f"conform-1.2.3-{self.platform_tag()}.tar.gz"
                said = result.stdout.splitlines()
                self.assertEqual(said[:3], ["Downloading the checksums of release latest", f"Downloading {archive}", "Downloading Lean 4.37.1 (about 1 GB)"])
                calls = (root / f"args-{terminal}").read_text().splitlines()
                for name in (archive, lean.name):
                    call, = [c for c in calls if name in c]
                    self.assertEqual("--progress-bar" in call, terminal, call)

    def test_download_latest_and_exact_version_urls(self):
        for requested in (None, "0.5.0-rc.1", "v0.5.0"):
            with self.subTest(requested=requested), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                version = (requested or "1.2.3").removeprefix("v")
                dist = self.release_fixture(root, version)
                path = self.restricted_path(root)
                curl = path / "curl"
                curl.write_text('#!/bin/sh\nwhile [ "$#" -gt 0 ]; do case "$1" in -o) out=$2; shift 2;; http*) url=$1; shift;; *) shift;; esac; done\nprintf "%s\\n" "$url" >> "$URL_LOG"\ncp "$FAKE_DIST/${url##*/}" "$out"\n')
                curl.chmod(0o755)
                env = dict(self.install_env(root), PATH=str(path), FAKE_DIST=str(dist), URL_LOG=str(root / "urls"))
                if requested:
                    env["CONFORM_VERSION"] = requested
                result = subprocess.run([self.shell, str(Path(__file__).with_name("install.sh")), "--no-lean"], env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                urls = (root / "urls").read_text().splitlines()
                base = f"https://github.com/jt05610/conform/releases/download/v{version}" if requested else "https://github.com/jt05610/conform/releases/latest/download"
                self.assertEqual(urls, [f"{base}/SHA256SUMS", f"{base}/conform-{version}-{self.platform_tag()}.tar.gz"])

    def test_available_checksum_tools(self):
        checked = 0
        for tool in ("sha256sum", "shasum"):
            if not shutil.which(tool):
                continue
            checked += 1
            with self.subTest(tool=tool), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                dist = self.release_fixture(root)
                path = self.restricted_path(root)
                (path / "curl").symlink_to(shutil.which("curl"))
                other = "shasum" if tool == "sha256sum" else "sha256sum"
                if (path / other).exists():
                    (path / other).unlink()
                result = subprocess.run([self.shell, str(Path(__file__).with_name("install.sh")), "--no-lean", "--from-dir", str(dist)], env=dict(self.install_env(root), PATH=str(path)), capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
        self.assertGreater(checked, 0)

    def test_unknown_version_names_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            path = self.restricted_path(root)
            (path / "curl").write_text("#!/bin/sh\nexit 22\n")
            (path / "curl").chmod(0o755)
            result = subprocess.run([self.shell, str(Path(__file__).with_name("install.sh")), "--no-lean"], env=dict(self.install_env(root), PATH=str(path), CONFORM_VERSION="9.9.9-rc.1"), capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("9.9.9-rc.1", result.stderr)
            self.assertFalse((root / "prefix").exists())

    def test_old_macos_refused_before_download(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            path = self.restricted_path(root)
            (path / "uname").unlink()
            (path / "uname").write_text('#!/bin/sh\ncase "$1" in -s) echo Darwin;; -m) echo arm64;; esac\n')
            (path / "uname").chmod(0o755)
            if (path / "sw_vers").exists(): (path / "sw_vers").unlink()
            (path / "sw_vers").write_text('#!/bin/sh\necho 13.6.9\n')
            (path / "sw_vers").chmod(0o755)
            (path / "curl").write_text('#!/bin/sh\ntouch "$CALLED"\nexit 1\n')
            (path / "curl").chmod(0o755)
            result = subprocess.run([self.shell, str(Path(__file__).with_name("install.sh"))], env=dict(self.install_env(root), PATH=str(path), CALLED=str(root / "called")), capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("14", result.stderr)
            self.assertFalse((root / "called").exists())
            self.assertFalse((root / "prefix").exists())

    def test_no_lean_preserves_existing_lean_and_trailing_slashes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dist = self.release_fixture(root)
            lean = self.make_lean(dist)
            script = str(Path(__file__).with_name("install.sh"))
            env = self.install_env(root)
            subprocess.run([self.shell, script, "--from-dir", str(dist)], env=env, check=True, capture_output=True)
            old_inode = (root / "prefix/lean/bin/lean").stat().st_ino
            lean.unlink()
            env["CONFORM_PREFIX"] += "////"
            result = subprocess.run([self.shell, script, "--no-lean", "--from-dir", str(dist)], env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((root / "prefix/lean/bin/lean").stat().st_ino, old_inode)

    def test_changed_prefix_error_names_link_and_action(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dist = self.release_fixture(root)
            (root / "bin").mkdir()
            (root / "bin/conform").symlink_to(root / "elsewhere/bin/conform")
            result = subprocess.run([self.shell, str(Path(__file__).with_name("install.sh")), "--no-lean", "--from-dir", str(dist)], env=self.install_env(root), capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(str(root / "elsewhere/bin/conform"), result.stderr)
            self.assertIn("remove", result.stderr.lower())

    def test_recovers_after_kill(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dist = self.release_fixture(root)
            lean = self.make_lean(dist)
            script = str(Path(__file__).with_name("install.sh"))
            cmd = [self.shell, script, "--from-dir", str(dist)]
            env = self.install_env(root)
            subprocess.run(cmd, env=env, check=True, capture_output=True)
            inode = (root / "prefix/lean/bin/lean").stat().st_ino
            lean.unlink()
            path = self.restricted_path(root)
            (path / "curl").symlink_to(shutil.which("curl"))
            real_mv = str((path / "mv").resolve())
            (path / "mv").unlink()
            (path / "mv").write_text(f'#!/bin/sh\ncase "$*" in *.installing/new\\ *) kill -KILL "$PPID"; exit 1;; esac\nexec "{real_mv}" "$@"\n')
            (path / "mv").chmod(0o755)
            killed = subprocess.run(cmd, env=dict(env, PATH=str(path)), capture_output=True)
            self.assertNotEqual(killed.returncode, 0)
            self.assertFalse((root / "prefix").exists())
            env["CONFORM_BIN_DIR"] = str(root / "new-bin")
            result = subprocess.run(cmd, env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((root / "prefix/lean/bin/lean").stat().st_ino, inode)
            self.assertFalse((root / "prefix.installing").exists())

    def test_active_run_is_not_cleaned(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dist = self.release_fixture(root)
            path = self.restricted_path(root)
            curl = path / "curl"
            curl.write_text('#!/bin/sh\necho ready > "$READY"\nwhile [ ! -f "$RELEASE" ]; do sleep 0.1; done\nexit 1\n')
            curl.chmod(0o755)
            script = str(Path(__file__).with_name("install.sh"))
            env = dict(self.install_env(root), PATH=str(path), READY=str(root / "ready"), RELEASE=str(root / "release-flag"))
            first = subprocess.Popen([self.shell, script, "--no-lean"], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            try:
                deadline = time.monotonic() + 10
                while not (root / "ready").exists() and time.monotonic() < deadline:
                    time.sleep(0.05)
                self.assertTrue((root / "ready").exists())
                second = subprocess.run([self.shell, script, "--no-lean", "--from-dir", str(dist)], env=env, capture_output=True, text=True)
                self.assertNotEqual(second.returncode, 0)
                self.assertIn(f"Another install (process {first.pid}) is running", second.stderr)
                self.assertTrue((root / "prefix.installing" / f"owner.{first.pid}").exists())
            finally:
                (root / "release-flag").touch()
                first.communicate(timeout=10)

    def installed(self, root):
        """A release folder, an existing install of it, and the command that repeats it."""
        dist = self.release_fixture(root)
        cmd = [self.shell, str(Path(__file__).with_name("install.sh")), "--no-lean", "--from-dir", str(dist)]
        env = self.install_env(root)
        subprocess.run(cmd, env=env, check=True, capture_output=True)
        return cmd, env

    def dead_pid(self):
        process = subprocess.Popen(["true"])
        process.wait()
        return process.pid

    def assert_working_install(self, root):
        self.assertEqual((root / "prefix/.conform-install").read_text().strip(), "1.2.3")
        subprocess.run([str(root / "bin/conform"), "--version"], check=True)
        self.assertFalse((root / "prefix.installing").exists())

    def paused_install(self, root, name, cmd, env, match, after=False):
        """Start an install that stops at the mkdir, mv or cp call matching "COUNT TOOL ARGS"."""
        (root / name).mkdir()
        path = self.restricted_path(root / name)
        (path / "curl").symlink_to(shutil.which("curl"))
        for tool in ("mkdir", "mv", "cp"):
            real = (path / tool).resolve()
            (path / tool).unlink()
            (path / tool).write_text(f"""#!/bin/sh
n=0; [ ! -f "$STATE/count" ] || read n < "$STATE/count"; n=$((n+1)); echo $n > "$STATE/count"
pause() {{ : > "$STATE/ready"; while [ ! -f "$STATE/go" ]; do sleep 0.05; done; }}
hit=; case "$n {tool} $*" in $MATCH) hit=1;; esac
[ -z "$hit" ] || [ -n "$AFTER" ] || pause
"{real}" "$@"; status=$?
[ -z "$hit" ] || [ -z "$AFTER" ] || pause
exit $status
""")
            (path / tool).chmod(0o755)
        state = root / name
        env = dict(env, PATH=str(path), STATE=str(state), MATCH=match, AFTER="1" if after else "")
        process = subprocess.Popen(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        deadline = time.monotonic() + 20
        while not (state / "ready").exists() and process.poll() is None and time.monotonic() < deadline:
            time.sleep(0.02)
        return process, state

    def test_two_installs_overlapping_at_each_step(self):
        for after in (False, True):
            for step in range(1, 30):
                with self.subTest(step=step, after=after), tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    cmd, env = self.installed(root)
                    first, state = self.paused_install(root, "first", cmd, env, f"{step} *", after)
                    paused = (state / "ready").exists()
                    second = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=20)
                    (state / "go").touch()
                    _, error = first.communicate(timeout=20)
                    self.assertIn(0, (first.returncode, second.returncode), error + second.stderr)
                    self.assert_working_install(root)
                if not paused:
                    break
            self.assertGreater(step, 3)

    def test_takeover_with_an_old_observation_leaves_the_new_owner_alone(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cmd, env = self.installed(root)
            stage = root / "prefix.installing"
            stage.mkdir()
            dead = self.dead_pid()
            (stage / f"owner.{dead}").touch()
            late, late_state = self.paused_install(root, "late", cmd, env, f"* mv *owner.{dead} *")
            self.assertTrue((late_state / "ready").exists())
            winner, winner_state = self.paused_install(root, "winner", cmd, env, "* cp *")
            self.assertTrue((winner_state / "ready").exists())
            (late_state / "go").touch()
            _, error = late.communicate(timeout=20)
            self.assertNotEqual(late.returncode, 0)
            self.assertIn(f"process {winner.pid}", error)
            self.assertTrue((stage / f"owner.{winner.pid}").exists())
            (winner_state / "go").touch()
            _, error = winner.communicate(timeout=20)
            self.assertEqual(winner.returncode, 0, error)
            self.assert_working_install(root)

    def test_takes_over_dead_and_ownerless_folders(self):
        for owner in ("dead", "own", "none"):
            with self.subTest(owner=owner), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                cmd, env = self.installed(root)
                stage = root / "prefix.installing"
                stage.mkdir()
                if owner == "none":
                    result = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=20)
                else:
                    (root / "prefix").rename(stage / "old")
                    (stage / "new").mkdir()
                    (stage / "new/partial").touch()
                    # exec keeps the process id, so "$$" here is the installer's own.
                    pid = "$$" if owner == "own" else str(self.dead_pid())
                    result = subprocess.run([self.shell, "-c", f': > "$0/owner.{pid}"; exec "$@"', str(stage), *cmd], env=env, capture_output=True, text=True, timeout=20)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertFalse((root / "prefix/partial").exists())
                self.assert_working_install(root)

    def test_leaves_a_folder_it_cannot_take(self):
        for name in (f"owner.{os.getpid()}", "keep"):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                cmd, env = self.installed(root)
                stage = root / "prefix.installing"
                stage.mkdir()
                (stage / name).touch()
                result = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=20)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(str(stage), result.stderr)
                if name != "keep":
                    self.assertIn(f"Another install (process {os.getpid()}) is running", result.stderr)
                self.assertTrue((stage / name).exists())

    def test_keeps_the_saved_install_when_the_prefix_is_not_ours(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cmd, env = self.installed(root)
            stage = root / "prefix.installing"
            stage.mkdir()
            (stage / f"owner.{self.dead_pid()}").touch()
            (root / "prefix").rename(stage / "old")
            (root / "prefix").mkdir()
            for _ in range(2):
                result = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=20)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(str(stage / "old"), result.stderr)
                self.assertTrue((stage / "old/.conform-install").exists())

    def test_leaves_a_correct_link_alone(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cmd, env = self.installed(root)
            inode = (root / "bin/conform").lstat().st_ino
            subprocess.run(cmd, env=env, check=True, capture_output=True)
            self.assertEqual((root / "bin/conform").lstat().st_ino, inode)

    def test_failed_lean_download_names_file_and_release(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dist = self.release_fixture(root)
            path = self.restricted_path(root)
            (path / "curl").write_text('#!/bin/sh\ncase "$2" in *lean-*) exit 22;; esac\ncp "$FAKE_DIST/${2##*/}" "$4"\n')
            (path / "curl").chmod(0o755)
            env = dict(self.install_env(root), PATH=str(path), FAKE_DIST=str(dist), CONFORM_VERSION="1.2.3")
            result = subprocess.run([self.shell, str(Path(__file__).with_name("install.sh"))], env=env, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertRegex(result.stderr, r"lean-4\.37\.1-\S+\.zip from release 1\.2\.3")
            self.assertFalse((root / "prefix").exists())
            self.assertFalse((root / "prefix.installing").exists())


# macOS runs /bin/sh as bash, Debian and Ubuntu as dash: where the two differ, run under both.
@unittest.skipUnless(os.path.exists("/bin/dash") and os.path.realpath("/bin/sh") != os.path.realpath("/bin/dash"),
                     "there is no dash besides /bin/sh")
class DashInstallerTest(InstallerTest):
    shell = "/bin/dash"


if __name__ == "__main__":
    unittest.main()
