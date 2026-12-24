package bootstrap

import (
	"errors"
	"os"
	"os/exec"
	"os/signal"
)

// Run runs the program at exe and ends with its exit code; Windows cannot turn
// one process into another. It returns only when the program does not start.
func Run(exe string, args []string) error {
	// Ctrl-C reaches both processes; the program decides what it means.
	signal.Ignore(os.Interrupt)
	cmd := exec.Command(exe, args...) //nolint:gosec // the release just verified
	cmd.Stdin, cmd.Stdout, cmd.Stderr = os.Stdin, os.Stdout, os.Stderr
	err := cmd.Run()
	if exit, ok := errors.AsType[*exec.ExitError](err); ok {
		os.Exit(exit.ExitCode())
	}
	if err == nil {
		os.Exit(0)
	}
	return err
}
