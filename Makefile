VERSION ?= $(shell git describe --tags --dirty 2>/dev/null || echo dev)
COMMIT  ?= $(shell git rev-parse --short HEAD 2>/dev/null)
# The commit's date, as in a release, so the same commit builds the same binary.
DATE    ?= $(shell TZ=UTC git log -1 --date=format-local:%Y-%m-%d --format=%cd 2>/dev/null)
# Dev tools, pinned in tools/go.mod: nothing to install, nothing read from PATH.
GOTOOL  := go tool -modfile=tools/go.mod
# rust-toolchain.toml pins the compiler, rustfmt and clippy.
MANIFEST := --manifest-path rust/Cargo.toml
# cargo-deny, pinned here and built once into bin/tools.
CARGO_DENY_VERSION := 0.22.3
CARGO_DENY := bin/tools/cargo-deny-$(CARGO_DENY_VERSION)/bin/cargo-deny
EXE := $(shell go env GOEXE)

.PHONY: build build-go test test-go test-rust parity test-upgrade spec it lint lint-workflows fmt vet vulncheck clean release rust-toolchain

# ytrack for this machine. Releases are built by .github/workflows/build.yml, on Linux with musl.
build: rust-toolchain
	YTRACK_VERSION="$(patsubst v%,%,$(VERSION))" YTRACK_COMMIT="$(COMMIT)" YTRACK_DATE="$(DATE)" \
		cargo build --release --locked $(MANIFEST) --target-dir rust/target
	@mkdir -p bin
	@rm -f bin/ytrack$(EXE)
	cp rust/target/release/ytrack$(EXE) bin/ytrack$(EXE)

# The Go implementation rust/ replaced: never released, the reference of the parity suite.
build-go:
	go build -trimpath -ldflags "-s -w -X github.com/BrainerVirus/youtrack-cli/internal/build.Version=$(VERSION)" \
		-o bin/ytrack-go$(EXE) ./cmd/ytrack-go

# rustup installs what rust-toolchain.toml names; a cargo without rustup is used as it is.
rust-toolchain:
	@! command -v rustup >/dev/null || rustup show active-toolchain >/dev/null 2>&1 || rustup toolchain install

test: test-go test-rust

# This includes the upgrade suite, and builds the binaries it needs.
test-go: rust-toolchain
	go test -race ./...

test-rust: rust-toolchain
	cargo test --locked $(MANIFEST)

# The same command lines through ytrack and the Go reference, which must match.
# One test: make parity ARGS='-run TestParityHelp'
parity: rust-toolchain
	scripts/parity.sh $(ARGS)

# Go and Rust builds upgrading to each other from a fake GitHub.
test-upgrade: rust-toolchain
	go test -count=1 -v ./test/upgrade

# The command tree, completion data and character classes of rust/, written from Go's.
spec: rust-toolchain
	PARITY_SPEC="$(CURDIR)/rust/src/spec.rs" PARITY_COMPLETION=1 PARITY_UNICODE=1 \
		go test -count=1 -run '^Test(WriteSpec|CompletionData|UnicodeTables)$$' ./test/parity
	cargo fmt $(MANIFEST)

# Opt-in real-instance suite against your personal YouTrack Cloud instance,
# using the session from `ytrack auth login`: make it YTRACK_IT_PROJECT=<short name>
# [YTRACK_IT_HOST=<name>.youtrack.cloud]. It creates issues prefixed "ytrack-it <run id>"
# and tags named "ytrack-it-<run id>-*", and deletes them. See docs/integration-tests.md.
it: build
	YTRACK_IT=1 YTRACK_IT_BIN="$(CURDIR)/bin/ytrack" YTRACK_IT_PROJECT="$(YTRACK_IT_PROJECT)" \
		YTRACK_IT_HOST="$(YTRACK_IT_HOST)" \
		go test -count=1 -v -run '^TestIntegration$$' ./test/integration/

vet:
	go vet ./...

# The one lint definition: CI's lint job and `workit check lint` (.workit/checks.json)
# both run this target, so a local pass means a CI pass. golangci-lint (.golangci.yml)
# also reports gofumpt/goimports formatting; deadcode follows the whole program from
# main and the tests, exported code included, which golangci-lint's `unused` cannot.
# clippy's own settings, if any, go in rust/Cargo.toml.
lint: vet rust-toolchain
	$(GOTOOL) golangci-lint run ./...
	go mod tidy -diff
	cd tools && go mod tidy -diff
	@out="$$($(GOTOOL) deadcode -test ./...)"; test -z "$$out" || { echo "unreachable code (deadcode):"; echo "$$out"; exit 1; }
	cargo fmt --check $(MANIFEST)
	cargo clippy --locked --all-targets $(MANIFEST) -- -D warnings

# The workflows' own lint, also run by .github/workflows/workflows.yml. actionlint cannot
# join tools/go.mod (it needs an older go.yaml.in/yaml/v4 than golangci-lint's gosec), so
# its version is pinned here. zizmor is not a Go tool: CI runs it pinned (zizmor-action);
# here it runs only if it is on PATH.
ACTIONLINT := go run github.com/rhysd/actionlint/cmd/actionlint@v1.7.12

lint-workflows:
	$(ACTIONLINT)
	@if command -v zizmor >/dev/null 2>&1; then zizmor --offline --config .github/zizmor.yml .github/workflows; \
	else echo "zizmor not on PATH: skipped (CI runs it)" >&2; fi

# Known vulnerabilities that the Go code actually reaches (govulncheck), and the
# crates ytrack ships: advisories, licences, sources and bans (rust/deny.toml).
vulncheck: rust-toolchain $(CARGO_DENY)
	$(GOTOOL) govulncheck ./...
	$(CARGO_DENY) --locked $(MANIFEST) check

$(CARGO_DENY):
	cargo install --quiet --locked --root bin/tools/cargo-deny-$(CARGO_DENY_VERSION) cargo-deny@$(CARGO_DENY_VERSION)

fmt: rust-toolchain
	$(GOTOOL) golangci-lint fmt ./...
	cargo fmt $(MANIFEST)

clean:
	rm -rf bin rust/target

# Cut a release: make release VERSION=v0.1.0
# Tags the current origin/main and pushes the tag; .github/workflows/release.yml does the rest.
# There is no local dry run: the Build workflow builds every platform on a pull request,
# and a release candidate (vX.Y.Z-rc.N) goes through the whole release.
release:
	@test "$(origin VERSION)" = "command line" \
		|| { echo "usage: make release VERSION=vX.Y.Z (VERSION must be given on the command line)" >&2; exit 1; }
	@echo "$(VERSION)" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$$' \
		|| { echo "usage: make release VERSION=vX.Y.Z (got '$(VERSION)')" >&2; exit 1; }
	@! echo "$(VERSION)" | grep -Eq -- '-[0-9]+-g[0-9a-f]+' \
		|| { echo "'$(VERSION)' looks like git describe output, not a release version" >&2; exit 1; }
	@test "$$(git branch --show-current)" = main || { echo "release from main" >&2; exit 1; }
	@test -z "$$(git status --porcelain)" || { echo "working tree is not clean" >&2; exit 1; }
	git fetch origin main --tags
	@test "$$(git rev-parse HEAD)" = "$$(git rev-parse origin/main)" \
		|| { echo "main is not at origin/main; pull first" >&2; exit 1; }
	$(MAKE) test
	git tag -a $(VERSION) -m "ytrack $(VERSION)"
	git push origin refs/tags/$(VERSION)
