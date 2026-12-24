package upgrade

import (
	"errors"
	"syscall"
)

func signal(int, syscall.Signal) error { return errors.ErrUnsupported }
