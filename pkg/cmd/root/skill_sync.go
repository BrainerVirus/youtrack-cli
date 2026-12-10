package root

import (
	"testing"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/youtrack-cli/internal/build"
	"github.com/BrainerVirus/youtrack-cli/internal/skill"
	"github.com/BrainerVirus/youtrack-cli/internal/update"
)

// skillSyncOff turns the refresh off in test binaries, whose commands run
// against the real home directory unless a test opts in (SetSkillSync).
var skillSyncOff = testing.Testing()

// refreshSkills keeps the agent skill copies ytrack installed at the running
// version, so an upgrade never leaves an older skill behind. It runs before
// every command and is silent and best-effort: it never prints, and nothing
// it fails to read or write changes the command's outcome.
//
// It records the copies found unrecorded in the home-level skills
// directories (skill.OpenRegistry). When this binary is a release, no
// managed copy is newer than it, and it is newer than the version the copies
// were last synced to or equal to it with a managed copy older (one adopted
// after that sync), it rewrites every managed copy
// (skill.Registry.SyncNoWait): a copy another install is updating is
// skipped, not waited for, a copy the user deleted is forgotten, never
// re-created, and a copy in a repository is left for `ytrack skill install
// --dir`. The synced version advances only when every copy was rewritten.
// Both take the registry lock without waiting, skipping when another ytrack
// holds it. Development builds, and a release older than the synced one,
// write no copy, so two ytrack binaries on PATH never undo each other.
func refreshSkills(cmd *cobra.Command) {
	if skillSyncOff {
		return
	}
	for c := cmd; c != nil; c = c.Parent() {
		switch c.Name() {
		case "skill", cobra.ShellCompRequestCmd, cobra.ShellCompNoDescRequestCmd:
			return // skill commands manage the registry themselves
		case "doctor", "feedback":
			return // they report the state as found and change nothing
		}
	}
	reg, err := skill.OpenRegistry()
	if err != nil || (!reg.Dirty() && !syncDue(reg)) {
		return
	}
	unlock, ok := skill.TryLock()
	if !ok {
		return
	}
	defer unlock()
	// Another ytrack may have changed the registry between the first read
	// and the lock.
	if reg, err = skill.OpenRegistry(); err != nil {
		return
	}
	if reg.Dirty() {
		_ = reg.Save()
	}
	if !syncDue(reg) {
		return
	}
	before := reg.Clone()
	_, _ = reg.SyncNoWait(build.Version)
	if !reg.Equal(before) {
		_ = reg.Save()
	}
}

// syncDue reports whether this binary should rewrite the recorded copies: it
// is a release, no managed copy is newer than it, and it is newer than the
// version they were last synced to (with no stamp, newer than some copy), or
// equal to it with a managed copy older than it.
func syncDue(reg *skill.Registry) bool {
	v := build.Version
	if len(reg.Dirs) == 0 || !isReleaseBuild(v) {
		return false
	}
	stamped := update.IsRelease(reg.Synced)
	if stamped && update.Newer(reg.Synced, v) {
		return false
	}
	older := 0
	for _, c := range reg.Copies(v) {
		switch {
		case !c.Managed || c.State == skill.StateMissing:
		case update.Newer(c.Version, v):
			return false // never rewrite a newer copy
		case c.Version != v:
			older++
		}
	}
	return older > 0 || (stamped && update.Newer(v, reg.Synced))
}

// isReleaseBuild reports whether v is a release version (see
// update.IsReleaseBuild).
func isReleaseBuild(v string) bool { return update.IsReleaseBuild(v) }
