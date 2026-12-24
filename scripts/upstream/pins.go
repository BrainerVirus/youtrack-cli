package main

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strings"
)

// Files the tool reads, relative to the repository root.
const (
	fileGoMod      = "go.mod"
	fileToolsGoMod = "tools/go.mod"
	fileRelease    = ".github/workflows/release.yml"
	fileRust       = "rust-toolchain.toml"
	fileContract   = "api/contract/youtrack-contract.json"
	fileSnapshot   = "api/contract/openapi-snapshot.json"
)

// keyModules are the modules whose next major the tool watches: a new major
// is a new module path, which Dependabot never proposes. v0 modules are left
// out (their v1 keeps the path, so Dependabot proposes it as a major PR).
var keyModules = []struct{ path, file string }{
	{"github.com/spf13/cobra", fileGoMod},
	{"github.com/spf13/pflag", fileGoMod},
	{"github.com/cli/go-gh/v2", fileGoMod},
	{"github.com/cli/browser", fileGoMod},
	{"github.com/sigstore/sigstore-go", fileGoMod},
	{"github.com/golangci/golangci-lint/v2", fileToolsGoMod},
}

// Pins is what the repository pins today.
type Pins struct {
	// Go is the toolchain CI uses: go.mod's toolchain line, or its go line
	// when there is none.
	Go       string            `json:"go"`
	GoMod    string            `json:"-"`
	Modules  map[string]string `json:"modules"` // key module path -> version
	Rust     string            `json:"rust"`
	Cosign   string            `json:"cosign"`
	Snapshot []byte            `json:"-"`
	Contract []byte            `json:"-"`
}

var (
	reToolchain = regexp.MustCompile(`(?m)^toolchain go(\S+)[ \t]*$`)
	reGoLine    = regexp.MustCompile(`(?m)^go (\S+)[ \t]*$`)
	reRust      = regexp.MustCompile(`(?m)^channel = "(\d+\.\d+\.\d+)"[ \t]*$`)
	// release.yml: cosign-installer's `cosign-release: v3.1.6`.
	reCosign = regexp.MustCompile(`(?m)^\s+cosign-release: (v\d+\.\d+\.\d+)[ \t]*$`)
)

func readPins(root string) (Pins, error) {
	// A Windows checkout may have CRLF line endings; read every file as LF so
	// the patterns match and the snapshot compares equal to its regeneration.
	read := func(name string) (string, error) {
		b, err := os.ReadFile(filepath.Join(root, filepath.FromSlash(name))) //nolint:gosec // G703: fixed repository files under --root
		return strings.ReplaceAll(string(b), "\r\n", "\n"), err
	}
	var p Pins
	var err error
	if p.GoMod, err = read(fileGoMod); err != nil {
		return p, err
	}
	if m := reToolchain.FindStringSubmatch(p.GoMod); m != nil {
		p.Go = m[1]
	} else if m := reGoLine.FindStringSubmatch(p.GoMod); m != nil {
		p.Go = m[1]
	} else {
		return p, errors.New("go.mod has no go line")
	}
	mods := map[string]string{fileGoMod: p.GoMod}
	if mods[fileToolsGoMod], err = read(fileToolsGoMod); err != nil {
		return p, err
	}
	p.Modules = map[string]string{}
	for _, k := range keyModules {
		re := regexp.MustCompile(`(?m)^(?:require\s+|\t)` + regexp.QuoteMeta(k.path) + ` (v\S+)`)
		m := re.FindStringSubmatch(mods[k.file])
		if m == nil {
			return p, fmt.Errorf("%s does not require %s", k.file, k.path)
		}
		p.Modules[k.path] = m[1]
	}
	rel, err := read(fileRelease)
	if err != nil {
		return p, err
	}
	if m := reCosign.FindStringSubmatch(rel); m != nil {
		p.Cosign = m[1]
	} else {
		return p, fmt.Errorf("%s: cannot find the cosign version", fileRelease)
	}
	rust, err := read(fileRust)
	if err != nil {
		return p, err
	}
	if m := reRust.FindStringSubmatch(rust); m != nil {
		p.Rust = m[1]
	} else {
		return p, fmt.Errorf("%s: cannot find the exact Rust version", fileRust)
	}
	s, err := read(fileSnapshot)
	if err != nil {
		return p, err
	}
	p.Snapshot = []byte(s)
	c, err := read(fileContract)
	if err != nil {
		return p, err
	}
	p.Contract = []byte(c)
	return p, nil
}

// bumpToolchain rewrites go.mod's toolchain line to go<to>, adding one
// after the go line when there is none.
func bumpToolchain(gomod, to string) string {
	line := "toolchain go" + to
	if reToolchain.MatchString(gomod) {
		return reToolchain.ReplaceAllLiteralString(gomod, line)
	}
	loc := reGoLine.FindStringIndex(gomod)
	if loc == nil {
		return gomod
	}
	return gomod[:loc[1]] + "\n\n" + line + gomod[loc[1]:]
}
