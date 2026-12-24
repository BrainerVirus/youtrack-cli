#!/usr/bin/env bash
# Builds ytrack and the Go reference (cmd/ytrack-go) and runs the same command
# lines through both, which must match:
#   parity.sh [go test flags]
# Here and not in the Makefile, because CI's Windows runners have no make.
# PARITY_OS_KEYRING=1 also swaps logins through this machine's own keyring.
# PARITY_PROFILE=ci builds a release without its slow last step (rust/Cargo.toml).
set -euo pipefail
cd "$(dirname "$0")/.."

# One release version for both builds: only releases keep the skill current.
version=0.99.0 profile=${PARITY_PROFILE:-release}
root=$(go list -m -f '{{.Dir}}') exe=$(go env GOEXE)
out=bin/parity
mkdir -p "$out"
YTRACK_VERSION=$version cargo build --profile "$profile" --locked --manifest-path rust/Cargo.toml --target-dir rust/target &
cargo=$!
# Releases use -trimpath, without which Go finds time zones in this machine's
# GOROOT. ytrack brings its own zones to Windows, so there the reference keeps
# GOROOT's to compare with.
trim=-trimpath
if [ "$(go env GOOS)" = windows ]; then trim=; fi
go build $trim -ldflags "-X github.com/BrainerVirus/youtrack-cli/internal/build.Version=$version" -o "$out/ytrack-go$exe" ./cmd/ytrack-go
wait "$cargo"
rm -f "$out/ytrack$exe"
cp "rust/target/$profile/ytrack$exe" "$out/"

export PARITY_GO="$root/$out/ytrack-go$exe" PARITY_PORTS="rust=$root/$out/ytrack$exe"
go test -count=1 "$@" ./test/parity
