// Command ytrack finishes `go install github.com/BrainerVirus/youtrack-cli/cmd/ytrack@latest`.
//
// ytrack is written in Rust (rust/), which `go install` cannot build. This
// program replaces itself with the release of its own version on its first run,
// then runs the command it was given. See docs/design/rust-port.md.
package main

import (
	"errors"
	"fmt"
	"os"

	"github.com/BrainerVirus/youtrack-cli/internal/bootstrap"
	"github.com/BrainerVirus/youtrack-cli/internal/build"
)

func main() {
	exe, err := bootstrap.Self()
	if err == nil {
		err = bootstrap.New(build.Version, os.Stderr).Install(exe)
	}
	if err == nil {
		err = bootstrap.Run(exe, os.Args[1:])
	}
	fmt.Fprintf(os.Stderr, "ytrack: %v\n", err)
	if errors.Is(err, bootstrap.ErrCancelled) {
		os.Exit(2) // as ytrack does
	}
	os.Exit(1)
}
