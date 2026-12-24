package parity

import (
	"bytes"
	"encoding/binary"
	"maps"
	"os"
	"slices"
	"strings"
	"testing"
	"unicode"
)

const unicodeFile = "../../rust/src/unicode.bin"

// TestUnicodeTables compares the character classes of rust/src/unicode.rs with
// Go's, which regular expressions (--jq, feedback) and names are matched by. With
// PARITY_UNICODE=1 it writes them: a new Go release may bring a new Unicode.
func TestUnicodeTables(t *testing.T) {
	want := unicodeTables()
	if os.Getenv("PARITY_UNICODE") != "" {
		if err := os.WriteFile(unicodeFile, want, 0o644); err != nil { //nolint:gosec // a source file
			t.Fatal(err)
		}
		return
	}
	got, err := os.ReadFile(unicodeFile)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(got, want) {
		t.Errorf("%s is not Go's Unicode %s: run `make spec`", unicodeFile, unicode.Version)
	}
}

// unicodeTables is every class \p{} knows: the length of its names and its
// names, separated by |, the number of its ranges, and for each range how far it
// starts after the end of the last one, and its length less one. Numbers are
// varints.
func unicodeTables() []byte {
	names := map[*unicode.RangeTable][]string{}
	for name, table := range unicode.Categories {
		names[table] = append(names[table], canonical(name))
	}
	for name, table := range unicode.Scripts {
		names[table] = append(names[table], canonical(name))
	}
	for alias, name := range unicode.CategoryAliases {
		table := unicode.Categories[name]
		if alias = canonical(alias); !slices.Contains(names[table], alias) {
			names[table] = append(names[table], alias)
		}
	}
	byName := map[string]*unicode.RangeTable{}
	for table, all := range names {
		slices.Sort(all)
		byName[strings.Join(all, "|")] = table
	}
	var out []byte
	for _, name := range slices.Sorted(maps.Keys(byName)) {
		out = append(binary.AppendUvarint(out, uint64(len(name))), name...)
		var ranges [][2]rune
		for r := rune(0); r <= unicode.MaxRune; r++ {
			if !unicode.Is(byName[name], r) {
				continue
			}
			if n := len(ranges); n > 0 && ranges[n-1][1] == r-1 {
				ranges[n-1][1] = r
			} else {
				ranges = append(ranges, [2]rune{r, r})
			}
		}
		out = binary.AppendUvarint(out, uint64(len(ranges)))
		at := rune(0)
		for _, r := range ranges {
			out = binary.AppendUvarint(out, uint64(r[0]-at)) //nolint:gosec // never below 0
			out = binary.AppendUvarint(out, uint64(r[1]-r[0]))
			at = r[1]
		}
	}
	return out
}

// canonical is a name as regexp/syntax compares it: Old_Italic is Olditalic.
func canonical(name string) string {
	name = strings.ToLower(strings.NewReplacer("_", "", "-", "", " ", "").Replace(name))
	return strings.ToUpper(name[:1]) + name[1:]
}
