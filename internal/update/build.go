package update

import (
	"regexp"
	"strings"
)

// devBuild matches the versions of builds made between releases, which
// parse as semantic versions: the suffix `git describe --tags --dirty` adds
// (make build), and the Go pseudo-version `go build` or `go install` stamps
// at a commit (0.7.3-0.20261125120000-de37268abcd1, or
// 0.0.0-20261125120000-de37268abcd1).
var devBuild = regexp.MustCompile(`-[0-9]+-g[0-9a-f]+(-dirty)?$|-dirty$|[-.][0-9]{14}-[0-9a-f]{12}$`)

// IsReleaseBuild reports whether v is a release version: semantic, with no
// build metadata (Go stamps "+dirty" on a build of a modified checkout), and
// not a development build (devBuild).
func IsReleaseBuild(v string) bool {
	return IsRelease(v) && !strings.Contains(v, "+") && !devBuild.MatchString(v)
}
