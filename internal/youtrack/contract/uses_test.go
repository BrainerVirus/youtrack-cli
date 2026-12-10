package contract

import (
	"bytes"
	"encoding/json"
	"os"
	"reflect"
	"testing"
)

const usesContract = `{
 "endpoints": [{"method": "GET", "path": "/issues"}],
 "undocumented": [{"method": "GET", "path": "/config"}],
 "types": {"Issue": {"id": [], "summary": [], "project": ["Project"]}, "Tag": {"name": []}},
 "writes": {"Issue": ["summary", "tags"]}
}`

func TestAffectsOnlyWhatTheContractUses(t *testing.T) {
	u, err := LoadUses([]byte(usesContract))
	if err != nil {
		t.Fatal(err)
	}
	if want := []string{"Issue", "Tag"}; !reflect.DeepEqual(u.Types, want) {
		t.Errorf("Types = %v, want %v", u.Types, want)
	}
	for _, tc := range []struct {
		change Change
		want   bool
	}{
		{Change{"removed", "GET /issues"}, true},
		{Change{"deprecated", "GET /issues"}, true},
		{Change{"removed", "POST /issues"}, false},      // an operation ytrack never calls
		{Change{"removed", "GET /config"}, false},       // undocumented: not in the description anyway
		{Change{"removed", "Issue.project"}, true},      // read
		{Change{"deprecated", "Issue.tags"}, true},      // written only
		{Change{"removed", "Issue.votes"}, false},       // an attribute ytrack does not touch
		{Change{"removed", "Tag"}, true},                // a whole entity
		{Change{"new", "Issue.pinned"}, false},          // additive
		{Change{"no longer deprecated", "Tag"}, false},  // additive
		{Change{"new", "GET /issues/{id}/holo"}, false}, // additive
	} {
		if got := u.Affects(tc.change); got != tc.want {
			t.Errorf("Affects(%v) = %v, want %v", tc.change, got, tc.want)
		}
	}
	if _, err := LoadUses([]byte("{")); err == nil {
		t.Error("a broken contract parsed")
	}
}

// The committed snapshot is exactly what JSON renders, so a refresh PR shows
// only what changed upstream.
func TestSnapshotFileIsCanonical(t *testing.T) {
	b, err := os.ReadFile(snapshotFile)
	if err != nil {
		t.Fatal(err)
	}
	var s Snapshot
	if err := json.Unmarshal(b, &s); err != nil {
		t.Fatal(err)
	}
	again, err := s.JSON()
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(b, again) {
		t.Errorf("%s is not in the form Snapshot.JSON writes; refresh it", snapshotFile)
	}
}
