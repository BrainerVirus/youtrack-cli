package upgrade

import (
	"errors"
	"os"
	"os/exec"
	"syscall"
)

func signal(int, syscall.Signal) error { return errors.ErrUnsupported }

// ownGroup lets interrupt reach cmd and what it runs, and not the tests.
func ownGroup(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{CreationFlags: syscall.CREATE_NEW_PROCESS_GROUP}
}

// interrupt sends Ctrl-Break: Windows cannot send Ctrl-C to one group.
func interrupt(p *os.Process) error {
	ok, _, err := syscall.NewLazyDLL("kernel32.dll").NewProc("GenerateConsoleCtrlEvent").Call(syscall.CTRL_BREAK_EVENT, uintptr(p.Pid))
	if ok == 0 {
		return err
	}
	return nil
}
