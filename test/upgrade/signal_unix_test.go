//go:build !windows

package upgrade

import "syscall"

func signal(pid int, s syscall.Signal) error { return syscall.Kill(pid, s) }
