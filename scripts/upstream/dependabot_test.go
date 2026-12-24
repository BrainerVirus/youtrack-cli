package main

import (
	"os"
	"slices"
	"testing"

	"gopkg.in/yaml.v3"
)

// A grouped PR waits for a human as soon as one of its dependencies does, and
// merges the rest with it, so what is always reviewed must not share a group
// with what merges itself.
func TestDependabotKeepsReviewedDependenciesOutOfTheGroups(t *testing.T) {
	b, err := os.ReadFile("../../.github/dependabot.yml")
	if err != nil {
		t.Fatal(err)
	}
	var cfg struct {
		Updates []struct {
			Ecosystem string `yaml:"package-ecosystem"`
			Cooldown  struct {
				Days int `yaml:"default-days"`
			} `yaml:"cooldown"`
			Groups map[string]struct {
				Patterns []string `yaml:"patterns"`
				Exclude  []string `yaml:"exclude-patterns"`
			} `yaml:"groups"`
		} `yaml:"updates"`
	}
	if err := yaml.Unmarshal(b, &cfg); err != nil {
		t.Fatal(err)
	}
	var excluded []string
	for _, u := range cfg.Updates {
		if u.Cooldown.Days < 7 {
			t.Errorf("%s: a cooldown of %d days, want a week", u.Ecosystem, u.Cooldown.Days)
		}
		for name, g := range u.Groups {
			excluded = append(excluded, g.Exclude...)
			if slices.Equal(g.Patterns, []string{"*"}) {
				continue
			}
			for _, p := range g.Patterns {
				if !slices.Contains(reviewed, p) {
					t.Errorf("group %s takes %s, which is not in `reviewed`", name, p)
				}
			}
		}
	}
	slices.Sort(excluded)
	want := slices.Sorted(slices.Values(reviewed))
	if !slices.Equal(excluded, want) {
		t.Errorf("dependabot.yml keeps %q out of its groups, `reviewed` is %q", excluded, want)
	}
}
