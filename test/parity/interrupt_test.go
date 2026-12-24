package parity

import (
	"bytes"
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"strings"
	"syscall"
	"testing"
	"time"
)

// TestParityInterrupted sends Ctrl-C and SIGTERM to commands that wait for the
// server. A comment written in the editor must survive it.
func TestParityInterrupted(t *testing.T) {
	b := builds(t)
	if runtime.GOOS == "windows" {
		t.Skip("no signals to send on Windows")
	}
	saved := regexp.MustCompile(`saved in (\S+)`)
	for _, c := range []struct {
		name, method string
		args         []string
	}{
		{"a read", http.MethodGet, []string{"issue", "list"}},
		{"JSON", http.MethodGet, []string{"api", "/issues", "--jq", "."}},
		{"a write", http.MethodPost, []string{"issue", "comment", "APP-1", "--body", "text"}},
		{"a comment from the editor", http.MethodPost, []string{"issue", "comment", "APP-1", "--editor"}},
		{"a comment changed in the editor", http.MethodPost, []string{"issue", "comment", "edit", "APP-1", "4-1", "--editor"}},
		{"a work item", http.MethodPost, []string{"work-item", "add", "APP-1", "--duration", "5m"}},
	} {
		for _, sig := range []os.Signal{os.Interrupt, syscall.SIGTERM} {
			t.Run(c.name+"/"+sig.String(), func(t *testing.T) {
				t.Parallel()
				run := func(bin string) outcome {
					waiting := make(chan struct{}, 1)
					srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
						if r.Method != c.method {
							_, _ = io.WriteString(w, `{"id":"2-1","idReadable":"APP-1","project":{"id":"0-1","shortName":"APP"}}`)
							return
						}
						_, _ = io.Copy(io.Discard, r.Body)
						waiting <- struct{}{}
						<-r.Context().Done()
					}))
					defer srv.Close()
					dir := t.TempDir()
					ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
					defer cancel()
					cmd := exec.CommandContext(ctx, bin, c.args...)
					cmd.Dir = dir
					cmd.Env = []string{
						"HOME=" + dir, "TMPDIR=" + dir, "PATH=" + os.Getenv("PATH"), "YTRACK_HOST=" + srv.URL, "YTRACK_TOKEN=" + fakeToken,
						"YTRACK_NO_UPDATE_NOTIFIER=1", `YTRACK_EDITOR=sh -c 'printf "my long text" > "$0"'`,
					}
					var stdout, stderr bytes.Buffer
					cmd.Stdout, cmd.Stderr = &stdout, &stderr
					if err := cmd.Start(); err != nil {
						t.Fatal(err)
					}
					select {
					case <-waiting:
					case <-ctx.Done():
						t.Fatalf("no request: %s", &stderr)
					}
					if err := cmd.Process.Signal(sig); err != nil {
						t.Fatal(err)
					}
					_ = cmd.Wait()
					o := outcome{stdout: stdout.String(), stderr: strings.ReplaceAll(stderr.String(), srv.URL, "http://fake"), code: cmd.ProcessState.ExitCode()}
					if m := saved.FindStringSubmatch(o.stderr); m != nil {
						text, err := os.ReadFile(m[1])
						o.stderr = strings.ReplaceAll(o.stderr, m[1], "FILE") + string(text)
						if err != nil {
							t.Error(err)
						}
						_ = os.Remove(m[1])
					}
					left, _ := filepath.Glob(filepath.Join(dir, "ytrack-*"))
					if len(left) > 0 {
						t.Errorf("%s left %v", filepath.Base(bin), left)
					}
					return o
				}
				want := run(b.golang)
				if want.code != 2 || !strings.Contains(want.stderr, "cancelled") {
					t.Fatalf("Go: exit %d\n%s", want.code, want.stderr)
				}
				if strings.HasPrefix(c.name, "a comment ") && !strings.HasSuffix(want.stderr, "my long text") {
					t.Fatalf("Go kept no draft:\n%s", want.stderr)
				}
				compare(t, run(b.rust), want)
			})
		}
	}
}
