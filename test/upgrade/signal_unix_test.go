//go:build !windows

package upgrade

import (
	"os"
	"os/exec"
	"syscall"
)

func signal(pid int, s syscall.Signal) error { return syscall.Kill(pid, s) }

func ownGroup(*exec.Cmd) {}

// interrupt signals only the upgrade, not its process group.
func interrupt(p *os.Process) error { return p.Signal(os.Interrupt) }
