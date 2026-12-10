package doctor

import (
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/config"
	"github.com/BrainerVirus/youtrack-cli/internal/update"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmdutil"
)

// goInstall upgrades a build without the release verifier (go install),
// which cannot verify and install releases itself.
const goInstall = "go install github.com/" + update.Repo + "/cmd/ytrack@latest"

// executable returns the running binary's path; tests replace it.
var executable = os.Executable

// binaryName is ytrack's file name on this OS.
func binaryName() string {
	if runtime.GOOS == "windows" {
		return "ytrack.exe"
	}
	return "ytrack"
}

// resolved returns p with symbolic links resolved, or p.
func resolved(p string) string {
	if r, err := filepath.EvalSymlinks(p); err == nil {
		return r
	}
	return filepath.Clean(p)
}

// pathCopies returns every ytrack on PATH in PATH order, one per resolved
// file.
func pathCopies() []string {
	var out []string
	seen := map[string]bool{}
	for _, dir := range filepath.SplitList(os.Getenv("PATH")) {
		if dir == "" {
			continue
		}
		p := filepath.Join(dir, binaryName())
		fi, err := os.Stat(p) //nolint:gosec // looking for ytrack on PATH is the check
		if err != nil || fi.IsDir() || (runtime.GOOS != "windows" && fi.Mode()&0o111 == 0) {
			continue
		}
		if r := resolved(p); !seen[r] {
			seen[r] = true
			out = append(out, p)
		}
	}
	return out
}

// checkBinary reports which ytrack runs: its version and build, its path,
// the package manager that owns it, and other copies on PATH.
func checkBinary(f *cmdutil.Factory) Check {
	c := Check{ID: "ytrack.binary", Status: Pass}
	exe, err := executable()
	if err != nil {
		c.Status, c.Summary = Warn, "cannot tell where this ytrack is: "+err.Error()
		c.Fix = "run ytrack by its full path"
		return c
	}
	kind := "release"
	switch {
	case !update.IsReleaseBuild(f.AppVersion):
		kind = "development build"
	case !upgrade.HasVerifier():
		kind = "release version built from source, without the release verifier"
	}
	c.Summary = fmt.Sprintf("ytrack %s (%s, %s/%s) at %s", f.AppVersion, kind, runtime.GOOS, runtime.GOARCH, tilde(exe))
	if m := update.DetectManager(exe, resolved(exe)); m != nil {
		c.Summary += ", installed by " + m.Name
	}
	copies := pathCopies()
	self := resolved(exe)
	switch {
	case len(copies) == 0:
		c.Status = Warn
		c.Summary += "; no ytrack on PATH"
		c.Fix = "add " + tilde(filepath.Dir(exe)) + " to PATH"
	case resolved(copies[0]) != self:
		c.Status = Warn
		c.Summary += "; `ytrack` on PATH runs " + tilde(copies[0]) + " instead"
		c.Fix = "remove " + tilde(copies[0]) + " or put " + tilde(filepath.Dir(exe)) + " first on PATH"
	case len(copies) > 1:
		c.Status = Warn
		others := make([]string, 0, len(copies)-1)
		for _, p := range copies[1:] {
			others = append(others, tilde(p))
		}
		c.Summary += "; other copies on PATH: " + strings.Join(others, ", ")
		c.Fix = "remove the copies you do not use (" + strings.Join(others, ", ") + "); the first on PATH wins"
	}
	return c
}

// upgradeSettings says whether the release check and the background upgrade
// run, and why not.
func upgradeSettings(f *cmdutil.Factory, cfg *config.Config) (check, auto bool, why string) {
	switch {
	case !update.IsRelease(f.AppVersion):
		return false, false, "a development build"
	case isCI():
		return false, false, "CI"
	case envOn("YTRACK_NO_UPDATE_NOTIFIER"):
		return false, false, "YTRACK_NO_UPDATE_NOTIFIER"
	case cfg != nil && !cfg.CheckUpdate():
		return false, false, "check_update: false in config.yml"
	case envOn("YTRACK_NO_AUTO_UPGRADE"):
		return true, false, "YTRACK_NO_AUTO_UPGRADE"
	case cfg != nil && !cfg.AutoUpgrade():
		return true, false, "auto_upgrade: false in config.yml"
	}
	return true, true, ""
}

// checkVersion compares this ytrack with the latest release in the cached
// release check (state.yml); it makes no request.
func checkVersion(f *cmdutil.Factory, cfg *config.Config, statePath string) Check {
	c := Check{ID: "ytrack.version", Status: Pass}
	if !update.IsRelease(f.AppVersion) {
		c.Summary = "development build: not compared with releases"
		return c
	}
	s := update.ReadState(statePath)
	check, _, why := upgradeSettings(f, cfg)
	switch {
	case s.LatestVersion == "" && !check:
		c.Summary = "no release check (off by " + why + ")"
	case s.LatestVersion == "":
		c.Summary = "no release check has run yet; ytrack checks once a day"
	case update.Newer(s.LatestVersion, f.AppVersion):
		c.Status = Warn
		c.Summary = fmt.Sprintf("ytrack %s is available (this is %s)", s.LatestVersion, f.AppVersion)
		c.Fix = "ytrack upgrade"
		if !upgrade.HasVerifier() {
			c.Fix = goInstall
		}
		if exe, err := executable(); err == nil {
			if m := update.DetectManager(exe, resolved(exe)); m != nil {
				c.Fix = m.Command
			}
		}
	default:
		c.Summary = fmt.Sprintf("%s is the latest release (checked %s)", f.AppVersion, s.CheckedAt.Format(time.DateOnly))
	}
	return c
}

// checkUpgrade reports the release check and background upgrade settings,
// the last background upgrade and its log.
func checkUpgrade(f *cmdutil.Factory, cfg *config.Config, statePath string) Check {
	c := Check{ID: "ytrack.upgrade", Status: Pass}
	check, auto, why := upgradeSettings(f, cfg)
	dir := filepath.Dir(statePath)
	logPath := tilde(filepath.Join(dir, upgrade.LogFile))
	switch {
	case !check:
		c.Summary = "release check, notice and background upgrade off (" + why + ")"
	case !auto:
		c.Summary = "release notice on; background upgrade off (" + why + ")"
	case !upgrade.HasVerifier():
		c.Summary = "release notice on; background upgrade off (built from source without the release verifier; upgrade with " + goInstall + ")"
	default:
		c.Summary = "release notice and background upgrade on"
		if exe, err := executable(); err == nil {
			if m := update.DetectManager(exe, resolved(exe)); m != nil {
				c.Summary = "release notice on; background upgrade off (installed by " + m.Name + "; " + m.Command + ")"
			} else if !upgrade.DirWritable(filepath.Dir(resolved(exe))) {
				c.Status = Warn
				c.Summary = "background upgrade cannot run: " + tilde(filepath.Dir(resolved(exe))) + " is not writable"
				c.Fix = "run `ytrack upgrade` as the user who owns " + tilde(filepath.Dir(resolved(exe))) + ", or reinstall into a folder you own"
			}
		}
	}
	s := update.ReadState(statePath)
	if upgrade.LockHeld(filepath.Join(dir, upgrade.LockFile)) {
		c.Summary += "; an upgrade is running now"
	}
	if a := s.Auto; a.Error != "" {
		c.Status = Warn
		c.Summary += fmt.Sprintf("; the background upgrade to %s failed %d time(s), last on %s: %s; next try after %s; log: %s",
			a.FailedVersion, a.Failures, a.FailedAt.Format(time.DateOnly), a.Error, a.RetryAt.Format(time.DateOnly), logPath)
		c.Fix = "run `ytrack upgrade` to see the error and upgrade now (log: " + logPath + ")"
	} else if !s.Auto.UpgradedAt.IsZero() {
		c.Summary += fmt.Sprintf("; upgraded %s → %s in the background on %s", s.Auto.From, s.Auto.To, s.Auto.UpgradedAt.Format(time.DateOnly))
	}
	return c
}

func envOn(name string) bool {
	v := os.Getenv(name)
	return v != "" && v != "0" && v != "false"
}

func isCI() bool {
	return os.Getenv("CI") != "" || os.Getenv("BUILD_NUMBER") != "" || os.Getenv("RUN_ID") != ""
}
