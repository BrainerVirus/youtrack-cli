package contract

import (
	"encoding/json"
	"fmt"
	"sort"
)

// SnapshotComment heads api/contract/openapi-snapshot.json.
const SnapshotComment = "A digest of youtrack.jetbrains.com/api/openapi.json: every operation it lists and the attributes of the entities api/contract/youtrack-contract.json uses. The daily upstream workflow opens a PR refreshing it when nothing ytrack uses was removed or deprecated, and an issue otherwise; refresh it by hand with YTRACK_OPENAPI=<openapi.json> YTRACK_OPENAPI_SNAPSHOT_UPDATE=1 go test ./internal/youtrack/contract -run '^TestUpstreamChanges$'."

// JSON renders the snapshot as it is committed: SnapshotComment first,
// indented, with a final newline.
func (s Snapshot) JSON() ([]byte, error) {
	s.Comment = SnapshotComment
	b, err := json.MarshalIndent(s, "", "  ")
	if err != nil {
		return nil, err
	}
	return append(b, '\n'), nil
}

// Uses is what api/contract/youtrack-contract.json says ytrack relies on:
// the documented operations it calls and the attributes it reads or writes.
type Uses struct {
	// Types are the entities the contract records, sorted; a snapshot
	// digests exactly these.
	Types      []string
	operations map[string]bool // "METHOD /path"
	attrs      map[string]bool // "Entity.attribute"
}

// LoadUses reads youtrack-contract.json. Undocumented endpoints and types
// are left out: /api/openapi.json does not describe them.
func LoadUses(contractJSON []byte) (Uses, error) {
	var c struct {
		Endpoints []struct {
			Method string `json:"method"`
			Path   string `json:"path"`
		} `json:"endpoints"`
		Types  map[string]map[string]json.RawMessage `json:"types"`
		Writes map[string][]string                   `json:"writes"`
	}
	if err := json.Unmarshal(contractJSON, &c); err != nil {
		return Uses{}, fmt.Errorf("parsing the contract: %w", err)
	}
	u := Uses{operations: map[string]bool{}, attrs: map[string]bool{}}
	for _, e := range c.Endpoints {
		u.operations[e.Method+" "+e.Path] = true
	}
	for ty, attrs := range c.Types {
		u.Types = append(u.Types, ty)
		for a := range attrs {
			u.attrs[ty+"."+a] = true
		}
	}
	for ty, attrs := range c.Writes {
		for _, a := range attrs {
			u.attrs[ty+"."+a] = true
		}
	}
	sort.Strings(u.Types)
	return u, nil
}

// Affects reports whether a change takes away or deprecates something ytrack
// uses. New items and undeprecations never do; neither does a removed or
// deprecated attribute of a contract entity that ytrack does not touch.
func (u Uses) Affects(c Change) bool {
	if c.Kind != "removed" && c.Kind != "deprecated" {
		return false
	}
	if u.operations[c.Item] || u.attrs[c.Item] {
		return true
	}
	// A whole entity: every snapshot type is a contract type.
	for _, ty := range u.Types {
		if c.Item == ty {
			return true
		}
	}
	return false
}
