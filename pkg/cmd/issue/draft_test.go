package issue_test

import (
	"net/http"
	"net/http/httptest"
	"net/http/httputil"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// TestDrafts checks that a text from the editor is in a file, which stderr
// names, exactly when it was not sent.
func TestDrafts(t *testing.T) {
	const text = "A long careful text"
	comment := []string{"issue", "comment", "NSR-40", "--editor"}
	commentEdit := []string{"issue", "comment", "edit", "NSR-40", "4-1", "--editor"}
	create := []string{"issue", "create", "-p", "NSR", "-s", "x", "--editor"}
	edit := []string{"issue", "edit", "NSR-40", "--editor"}
	for _, c := range []struct {
		name, editor string
		args         []string
		undone       string // "" when no file may be left
		code         int
	}{
		{"a comment", text, comment, "", 0},
		{"a changed comment", text, commentEdit, "", 0},
		{"a new issue", text, create, "", 0},
		{"a changed issue", text, edit, "", 0},
		{"a refused comment", text, comment, "the comment was not posted", 1},
		{"a refused change of a comment", text, commentEdit, "the comment was not changed", 1},
		{"a refused issue", text, create, "the issue was not created", 1},
		{"a refused change of an issue", text, edit, "the issue was not changed", 1},
		{"a refused empty issue", " \n", create, "", 1},
		{"a comment and a failed editor", "fail after " + text, comment, "the comment was not posted", 1},
		{"a changed comment and a failed editor", "fail after " + text, commentEdit, "the comment was not changed", 1},
		{"a new issue and a failed editor", "fail after " + text, create, "the issue was not created", 1},
		{"a changed issue and a failed editor", "fail after " + text, edit, "the issue was not changed", 1},
		{"a failed editor that saved nothing", "fail", create, "", 1},
	} {
		t.Run(c.name, func(t *testing.T) {
			env, yt := writable(t)
			env.Interactive()
			useStubEditor(t, c.editor)
			tmp := t.TempDir()
			for _, k := range []string{"TMPDIR", "TEMP", "TMP"} {
				t.Setenv(k, tmp)
			}
			if strings.Contains(c.name, "refused") {
				target, err := url.Parse(yt.URL())
				if err != nil {
					t.Fatal(err)
				}
				pass := httputil.NewSingleHostReverseProxy(target)
				srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
					if r.Method == http.MethodGet {
						pass.ServeHTTP(w, r)
						return
					}
					w.WriteHeader(http.StatusForbidden)
				}))
				defer srv.Close()
				t.Setenv("YTRACK_HOST", srv.URL)
				t.Setenv("YTRACK_TOKEN", yt.Token)
			}
			if code := env.Run(c.args...); int(code) != c.code {
				t.Fatalf("exit %d, want %d\n%s", code, c.code, env.Stderr)
			}
			left, err := filepath.Glob(filepath.Join(tmp, "ytrack-*"))
			if err != nil {
				t.Fatal(err)
			}
			if c.undone == "" {
				if len(left) > 0 || strings.Contains(env.Stderr.String(), "saved in") {
					t.Errorf("left %v\n%s", left, env.Stderr)
				}
				return
			}
			if len(left) != 1 || !strings.Contains(env.Stderr.String(), "! "+c.undone+"; your text is saved in "+left[0]+"\n") {
				t.Fatalf("left %v\n%s", left, env.Stderr)
			}
			if b, err := os.ReadFile(left[0]); err != nil || string(b) != text {
				t.Errorf("draft = %q, %v", b, err)
			}
		})
	}
}
