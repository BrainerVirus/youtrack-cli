package doctor

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"runtime"
	"strings"
)

// checkDir checks that dir, where ytrack keeps what, can be read and
// written. A missing dir is fine when it can be created. On Unix, the files
// named in private must not be readable by others (the config files);
// secret files (credentials.yml) fail rather than warn, and both can be
// repaired with chmod 600.
func checkDir(id, what, dir string, private, secret []string) Check {
	c := Check{ID: id, Status: Pass}
	fi, err := os.Stat(dir)
	switch {
	case errors.Is(err, fs.ErrNotExist):
		parent := existingParent(dir)
		if !writable(parent) {
			c.Status, c.Summary = Fail, fmt.Sprintf("%s %s does not exist and %s is not writable", what, tilde(dir), tilde(parent))
			c.Fix = writeFix(parent)
			return c
		}
		c.Summary = fmt.Sprintf("%s %s (created on first use)", what, tilde(dir))
		return c
	case err != nil:
		c.Status, c.Summary, c.Fix = Fail, fmt.Sprintf("%s %s: %s", what, tilde(dir), err), writeFix(dir)
		return c
	case !fi.IsDir():
		c.Status, c.Summary = Fail, fmt.Sprintf("%s %s is a file, not a folder", what, tilde(dir))
		c.Fix = "move " + tilde(dir) + " away"
		return c
	}
	if _, err := os.ReadDir(dir); err != nil {
		c.Status, c.Summary, c.Fix = Fail, fmt.Sprintf("%s %s cannot be read: %s", what, tilde(dir), err), writeFix(dir)
		return c
	}
	if !writable(dir) {
		c.Status, c.Summary, c.Fix = Fail, fmt.Sprintf("%s %s is not writable", what, tilde(dir)), writeFix(dir)
		return c
	}
	c.Summary = fmt.Sprintf("%s %s is readable and writable", what, tilde(dir))
	if runtime.GOOS == "windows" {
		return c
	}
	var loose, cmds []string
	status := Pass
	fix := map[string]os.FileMode{}
	for _, name := range append(append([]string{}, private...), secret...) {
		p := filepath.Join(dir, name)
		fi, err := os.Stat(p)
		if err != nil || fi.Mode().Perm()&0o077 == 0 {
			continue
		}
		loose = append(loose, tilde(p))
		cmds = append(cmds, "chmod 600 "+tilde(p))
		fix[p] = 0o600
		status = Warn
		for _, s := range secret {
			if s == name {
				status = Fail
			}
		}
	}
	if len(loose) == 0 {
		return c
	}
	c.Status = status
	c.Summary = fmt.Sprintf("%s: other users can read %s", c.Summary, strings.Join(loose, ", "))
	c.Fix = strings.Join(cmds, " && ")
	c.repair = &repair{
		what: "restrict permissions: " + c.Fix,
		do: func() error {
			var errs []error
			for p, mode := range fix {
				if fi, err := os.Stat(p); err == nil && fi.Mode().Perm()&0o077 != 0 {
					errs = append(errs, os.Chmod(p, mode))
				}
			}
			return errors.Join(errs...)
		},
	}
	return c
}

func writeFix(dir string) string {
	if runtime.GOOS == "windows" {
		return "give your account write access to " + tilde(dir)
	}
	return "chmod u+rwx " + tilde(dir) + " (or chown it to your user)"
}

// existingParent returns the closest existing folder above dir.
func existingParent(dir string) string {
	for {
		parent := filepath.Dir(dir)
		if _, err := os.Stat(parent); err == nil || parent == dir {
			return parent
		}
		dir = parent
	}
}

// writable reports whether a file can be created in dir (a probe file is
// created and removed at once).
func writable(dir string) bool {
	f, err := os.CreateTemp(dir, ".ytrack-doctor-*")
	if err != nil {
		return false
	}
	name := f.Name()
	_ = f.Close()
	_ = os.Remove(name)
	return true
}
