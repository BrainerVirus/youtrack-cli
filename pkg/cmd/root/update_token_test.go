package root_test

import (
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/root"
)

// fakeToken is an invented token; no real one appears in the tests.
const fakeToken = "gho_FAKEtokenFORtests0000000000000000"

func TestUpdateCheckToken(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("the fake gh is a shell script")
	}
	// A gh first on PATH that would hand out a token, slowly, and records
	// every run: the check a command runs alongside itself must never start
	// it (only the detached refresh and `ytrack upgrade` may).
	dir := t.TempDir()
	calls := filepath.Join(dir, "calls")
	script := "#!/bin/sh\necho x >> '" + calls + "'\nsleep 1\necho gho_FROMgh\n"
	if err := os.WriteFile(filepath.Join(dir, "gh"), []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
	t.Cleanup(root.SetNoticeGrace(10 * time.Second))

	for _, tc := range []struct {
		name, env, want string
	}{
		{"given GH_TOKEN, the daily check sends it and never runs gh", fakeToken, "Bearer " + fakeToken},
		{"given no token variable, the daily check asks unauthenticated and never runs gh", "", ""},
	} {
		t.Run(tc.name, func(t *testing.T) {
			env, srv := noticeEnv(t)
			t.Setenv("GH_TOKEN", tc.env)
			var mu sync.Mutex
			var auth []string
			srv.Handle(func(_ http.ResponseWriter, r *http.Request) bool {
				mu.Lock()
				defer mu.Unlock()
				auth = append(auth, r.Header.Get("Authorization"))
				return false
			})
			runVersion(t, env)
			if !strings.Contains(env.Stderr.String(), noticeText) {
				t.Errorf("stderr = %q, want the notice", env.Stderr)
			}
			mu.Lock()
			defer mu.Unlock()
			if len(auth) != 1 || auth[0] != tc.want {
				t.Errorf("Authorization = %q, want [%q]", auth, tc.want)
			}
			if _, err := os.Stat(calls); err == nil {
				t.Error("the daily check ran gh")
			}
		})
	}
}
