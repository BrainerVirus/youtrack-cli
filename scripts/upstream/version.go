package main

import (
	"strconv"
	"strings"
)

// version is a dotted numeric version: 1.27.5, v2.20.6, 2026.3. Missing
// parts are zero.
type version struct {
	parts [3]int
	raw   string
}

// parseVersion reads "1.27.5", "go1.27.5", "v2.20.6" or "2026.3"; a
// pre-release ("go1.28rc1", "v3.0.0-rc.1") or anything else is not ok.
func parseVersion(s string) (version, bool) {
	raw := s
	s = strings.TrimPrefix(strings.TrimPrefix(s, "go"), "v")
	fields := strings.Split(s, ".")
	if len(fields) < 2 || len(fields) > 3 {
		return version{}, false
	}
	var v version
	for i, f := range fields {
		n, err := strconv.Atoi(f)
		if err != nil || n < 0 {
			return version{}, false
		}
		v.parts[i] = n
	}
	v.raw = raw
	return v, true
}

func (v version) major() int { return v.parts[0] }
func (v version) minor() int { return v.parts[1] }

// line is major.minor, the key of a feature line.
func (v version) line() string { return strconv.Itoa(v.major()) + "." + strconv.Itoa(v.minor()) }

// plain is the version without its "go" or "v" prefix.
func (v version) plain() string {
	return strings.TrimPrefix(strings.TrimPrefix(v.raw, "go"), "v")
}

func (v version) compare(o version) int {
	for i := range v.parts {
		if v.parts[i] != o.parts[i] {
			if v.parts[i] < o.parts[i] {
				return -1
			}
			return 1
		}
	}
	return 0
}

type change int

const (
	changeNone change = iota
	changePatch
	changeMinor
	changeMajor
)

func (c change) String() string { return [...]string{"none", "patch", "minor", "major"}[c] }

// classify says how far next moved from cur; changeNone when it is not newer.
func classify(cur, next version) change {
	switch {
	case next.compare(cur) <= 0:
		return changeNone
	case next.major() != cur.major():
		return changeMajor
	case next.minor() != cur.minor():
		return changeMinor
	default:
		return changePatch
	}
}

// newest picks the newest candidate per kind of change from cur.
func newest(cur version, candidates []version) map[change]version {
	out := map[change]version{}
	for _, c := range candidates {
		k := classify(cur, c)
		if k == changeNone {
			continue
		}
		if best, ok := out[k]; !ok || c.compare(best) > 0 {
			out[k] = c
		}
	}
	return out
}
