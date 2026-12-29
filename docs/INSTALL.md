# Install

## Supported systems

- Linux x86_64 with glibc 2.28 or newer
- macOS 14 or newer on Apple silicon

You need `curl`, `tar`, `gzip`, `unzip`, and `sha256sum` or `shasum`. `conform serve` also needs a
PostgreSQL database.

## Install the latest release

```sh
curl -fsSL https://github.com/jt05610/conform/releases/latest/download/install.sh | sh
```

The download is about 1 GB and the installed folder takes about 4 GB of disk, nearly all of both for Lean. Have 5 GB
free: the installer holds the download and the unpacked files at once.

The installer checks the checksum of everything it downloads. It writes two things:

- `~/.conform`: `conform`, the `celcheck` and `protoc` programs it calls, the `.proto` files, the
  licences, and Lean 4.37.1, which proves the models.
- `~/.local/bin/conform`: a link to the program.

Set `CONFORM_PREFIX` or `CONFORM_BIN_DIR` to use other folders. To skip the Lean download, set
`CONFORM_SKIP_LEAN=1`; proving a model then needs a Lean of your own.

## PATH

If `~/.local/bin` is not on your PATH, the installer prints the line to add to your shell's
startup file:

```sh
export PATH="$HOME/.local/bin:$PATH"
```

## A specific version

This also installs a prerelease:

```sh
curl -fsSL https://github.com/jt05610/conform/releases/latest/download/install.sh | CONFORM_VERSION=0.6.2 sh
```

## Update

Run the install command again. It replaces `~/.conform` and keeps a Lean that is already there.

## Remove

```sh
rm -rf ~/.conform ~/.local/bin/conform
```

## Build from source

You need [Bazelisk](https://github.com/bazelbuild/bazelisk) and, to prove models,
[Lean 4.37.1](https://lean-lang.org/install). In a clone of the repository:

```sh
bazel build //crates/conform-cli:conform //tools/celcheck:celcheck @protobuf//:protoc
dir="$HOME/conform-build"
mkdir -p "$dir/bin" "$dir/proto/google/protobuf"
cp bazel-bin/crates/conform-cli/conform bazel-bin/tools/celcheck/celcheck_/celcheck \
  "bazel-bin/external/protobuf+/protoc" "$dir/bin/"
cp -R proto/. "$dir/proto/"
cp "$(bazel info output_base)"/external/protobuf+/src/google/protobuf/*.proto "$dir/proto/google/protobuf/"
"$dir/bin/conform" --version
```

`conform` finds the other two programs and the `.proto` files by these relative places.
