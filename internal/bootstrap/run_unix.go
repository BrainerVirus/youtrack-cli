//go:build !windows

package bootstrap

import (
	"os"
	"syscall"
)

// Run turns this process into the program at exe, so signals, the terminal and
// the exit code are its own. It returns only when that fails.
func Run(exe string, args []string) error {
	return syscall.Exec(exe, append([]string{exe}, args...), os.Environ()) //nolint:gosec // the release just verified
}
