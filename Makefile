VERSION ?= $(shell git describe --tags --dirty 2>/dev/null || echo dev)
COMMIT  ?= $(shell git rev-parse --short HEAD 2>/dev/null)
DATE    ?= $(shell date -u +%Y-%m-%d)
PKG     := github.com/BrainerVirus/youtrack-cli/internal/build
LDFLAGS := -s -w -X $(PKG).Version=$(VERSION) -X $(PKG).Commit=$(COMMIT) -X $(PKG).Date=$(DATE)
# Dev tools, pinned in tools/go.mod: nothing to install, nothing read from PATH.
GOTOOL  := go tool -modfile=tools/go.mod

.PHONY: build test it lint lint-workflows fmt vet vulncheck clean release snapshot completions verifier-blob verifier-blobs

# ytrack embeds the ytrack-verify helper (cmd/ytrack-verify), which alone links
# sigstore-go, and runs it only to verify a release during `ytrack upgrade`
# (docs/design/upgrade-verifier.md). Release builds take -tags verifierblob and
# need the blob for their platform; without the tag a build cannot upgrade itself.
VERIFIER_DIR       := internal/upgrade/verifierblob
VERIFIER_PLATFORMS := linux/amd64 linux/arm64 darwin/amd64 darwin/arm64 windows/amd64 windows/arm64
HOST_PLATFORM      := $(shell go env GOOS)/$(shell go env GOARCH)

build: verifier-blob
	go build -trimpath -tags verifierblob -ldflags "$(LDFLAGS)" -o bin/ytrack ./cmd/ytrack

# The helper for the host platform (make build), or for every release platform.
verifier-blob:
	@$(MAKE) --no-print-directory verifier-blobs VERIFIER_PLATFORMS=$(HOST_PLATFORM)

# gzip -n: no name or time in the header, so the same commit gives the same blob.
verifier-blobs:
	@set -e; for p in $(VERIFIER_PLATFORMS); do \
		os=$${p%/*}; arch=$${p#*/}; out=$(VERIFIER_DIR)/ytrack-verify_$${os}_$${arch}; \
		CGO_ENABLED=0 GOOS=$$os GOARCH=$$arch go build -trimpath -ldflags "-s -w" -o $$out ./cmd/ytrack-verify; \
		gzip -n -9 -f $$out; echo "$$out.gz"; \
	done

test:
	go test -race ./...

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
lint: vet
	$(GOTOOL) golangci-lint run ./...
	go mod tidy -diff
	cd tools && go mod tidy -diff
	@out="$$($(GOTOOL) deadcode -test ./...)"; test -z "$$out" || { echo "unreachable code (deadcode):"; echo "$$out"; exit 1; }

# The workflows' own lint, also run by .github/workflows/workflows.yml. actionlint cannot
# join tools/go.mod (it needs an older go.yaml.in/yaml/v4 than golangci-lint's gosec), so
# its version is pinned here. zizmor is not a Go tool: CI runs it pinned (zizmor-action);
# here it runs only if it is on PATH.
ACTIONLINT := go run github.com/rhysd/actionlint/cmd/actionlint@v1.7.12

lint-workflows:
	$(ACTIONLINT)
	@if command -v zizmor >/dev/null 2>&1; then zizmor --offline --config .github/zizmor.yml .github/workflows; \
	else echo "zizmor not on PATH: skipped (CI runs it)" >&2; fi

# Known vulnerabilities that ytrack's code actually reaches (govulncheck).
vulncheck:
	$(GOTOOL) govulncheck ./...

fmt:
	$(GOTOOL) golangci-lint fmt ./...

clean:
	rm -rf bin dist completions $(VERIFIER_DIR)/*.gz

# Cut a release: make release VERSION=v0.1.0
# Tags the current origin/main and pushes the tag; .github/workflows/release.yml does the rest.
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
	go test -race ./...
	git tag -a $(VERSION) -m "ytrack $(VERSION)"
	git push origin refs/tags/$(VERSION)

# Shell completions packed into the release archives and the Homebrew cask.
completions:
	rm -rf completions
	mkdir completions
	go run ./cmd/ytrack completion bash > completions/ytrack.bash
	go run ./cmd/ytrack completion zsh > completions/_ytrack
	go run ./cmd/ytrack completion fish > completions/ytrack.fish

# Local release dry run into dist/ (needs goreleaser v2).
snapshot: completions verifier-blobs
	goreleaser release --snapshot --clean
