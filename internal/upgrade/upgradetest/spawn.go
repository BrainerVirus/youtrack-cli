package upgradetest

import (
	"sync"
	"testing"

	"github.com/BrainerVirus/youtrack-cli/internal/upgrade"
)

// Spawn is a background upgrade start that a Spawner recorded.
type Spawn struct {
	Exe     string
	Args    []string
	LogPath string
}

// Spawner records background upgrade starts instead of starting processes.
type Spawner struct {
	mu    sync.Mutex
	calls []Spawn
}

// Calls returns the starts recorded so far.
func (s *Spawner) Calls() []Spawn {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]Spawn(nil), s.calls...)
}

// FakeSpawn makes upgrade.Spawn record its calls, upgrade.Executable return
// exe and upgrade.HasVerifier report a release build, until the test ends. Tests that use it must not run in
// parallel.
func FakeSpawn(t *testing.T, exe string) *Spawner {
	t.Helper()
	s := &Spawner{}
	oldSpawn, oldExe, oldHas := upgrade.Spawn, upgrade.Executable, upgrade.HasVerifier
	upgrade.Spawn = func(exe string, args []string, logPath string) error {
		s.mu.Lock()
		defer s.mu.Unlock()
		s.calls = append(s.calls, Spawn{Exe: exe, Args: append([]string(nil), args...), LogPath: logPath})
		return nil
	}
	upgrade.Executable = func() (string, error) { return exe, nil }
	upgrade.HasVerifier = func() bool { return true }
	t.Cleanup(func() { upgrade.Spawn, upgrade.Executable, upgrade.HasVerifier = oldSpawn, oldExe, oldHas })
	return s
}
