package root_test

import (
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"testing"
)

// The diagrams in the markdown docs come in a light and a dark file, picked by
// GitHub's theme through <picture>. The two must stay the same drawing: they
// may differ only in the palette block between "/* palette:" and "/* end palette */".
var paletteBlock = regexp.MustCompile(`(?s)/\* palette:.*?/\* end palette \*/`)

func TestDarkDiagramsDifferOnlyInPalette(t *testing.T) {
	img := filepath.Join("..", "..", "..", "docs", "img")
	darks, err := filepath.Glob(filepath.Join(img, "*-dark.svg"))
	if err != nil || len(darks) == 0 {
		t.Fatalf("no dark diagrams under docs/img (%v)", err)
	}
	for _, dark := range darks {
		light := strings.TrimSuffix(dark, "-dark.svg") + ".svg"
		d, err := os.ReadFile(dark)
		if err != nil {
			t.Fatal(err)
		}
		l, err := os.ReadFile(light)
		if err != nil {
			t.Errorf("%s has no light twin: %v", filepath.Base(dark), err)
			continue
		}
		if len(paletteBlock.FindAll(l, -1)) != 1 || len(paletteBlock.FindAll(d, -1)) != 1 {
			t.Errorf("%s and %s need exactly one palette block each", filepath.Base(light), filepath.Base(dark))
			continue
		}
		if string(paletteBlock.ReplaceAll(l, nil)) != string(paletteBlock.ReplaceAll(d, nil)) {
			t.Errorf("%s and %s differ outside their palette blocks; change both", filepath.Base(light), filepath.Base(dark))
		}
	}
}

// GitHub draws the README banner at the column's width: about 358 px on a
// 390 px phone. Every text in it must stay at least 9 px there.
func TestBannerReadableOnPhones(t *testing.T) {
	const phoneColumn, minPx = 358.0, 9.0
	b, err := os.ReadFile(filepath.Join("..", "..", "..", "docs", "img", "banner.svg"))
	if err != nil {
		t.Fatal(err)
	}
	m := regexp.MustCompile(`viewBox="0 0 ([0-9.]+) [0-9.]+"`).FindSubmatch(b)
	if m == nil {
		t.Fatal("banner.svg has no viewBox")
	}
	width, err := strconv.ParseFloat(string(m[1]), 64)
	if err != nil {
		t.Fatal(err)
	}
	sizes := regexp.MustCompile(`font-size(?:="|:\s*)([0-9.]+)`).FindAllSubmatch(b, -1)
	if len(sizes) < 3 {
		t.Fatalf("found only %d font sizes in banner.svg; the scanner is broken", len(sizes))
	}
	for _, s := range sizes {
		size, err := strconv.ParseFloat(string(s[1]), 64)
		if err != nil {
			t.Fatal(err)
		}
		if px := size * phoneColumn / width; px < minPx {
			t.Errorf("font-size %s in a %s-wide viewBox shows at %.1f px on a phone, under %.0f px", s[1], m[1], px, minPx)
		}
	}
}

// Every diagram a markdown page shows has its dark twin next to it, offered
// through <picture>, so it matches the reader's GitHub theme.
func TestDocsDiagramsFollowTheTheme(t *testing.T) {
	repo := filepath.Join("..", "..", "..")
	pages, err := filepath.Glob(filepath.Join(repo, "docs", "*.md"))
	if err != nil {
		t.Fatal(err)
	}
	pages = append(pages, filepath.Join(repo, "README.md"))
	img := regexp.MustCompile(`<img src="([^"]+\.svg)"`)
	seen := 0
	for _, page := range pages {
		b, err := os.ReadFile(page)
		if err != nil {
			t.Fatal(err)
		}
		for _, m := range img.FindAllStringSubmatch(string(b), -1) {
			seen++
			dark := strings.TrimSuffix(m[1], ".svg") + "-dark.svg"
			if !strings.Contains(string(b), `<source media="(prefers-color-scheme: dark)" srcset="`+dark+`">`) {
				t.Errorf("%s: %s has no <source> for %s", filepath.Base(page), m[1], dark)
			}
			if _, err := os.Stat(filepath.Join(filepath.Dir(page), filepath.FromSlash(dark))); err != nil {
				t.Errorf("%s: %v", filepath.Base(page), err)
			}
		}
	}
	if seen < 3 {
		t.Errorf("found only %d diagrams in the docs; the scanner is broken", seen)
	}
}
