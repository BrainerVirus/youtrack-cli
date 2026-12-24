package parity

import (
	"bytes"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"
)

// TestParityReadMemory moves a file of 200 MB each way and checks that the Rust
// build never holds much of it.
func TestParityReadMemory(t *testing.T) {
	b := builds(t)
	const size, limit = 200 << 20, 40 << 10 // bytes, KiB
	block := bytes.Repeat([]byte("0123456789abcdef"), 1<<12)
	var received int64
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPost:
			received, _ = io.Copy(io.Discard, r.Body)
			_, _ = io.WriteString(w, "[]")
		case strings.HasSuffix(r.URL.Path, "/attachments"):
			if r.URL.Query().Get("$skip") == "0" {
				_, _ = io.WriteString(w, `[{"id":"8-1","name":"big","url":"/big"}]`)
				return
			}
			_, _ = io.WriteString(w, "[]")
		default:
			w.Header().Set("Content-Length", fmt.Sprint(size))
			for range size / len(block) {
				_, _ = w.Write(block)
			}
		}
	}))
	defer srv.Close()
	dir := t.TempDir()
	run := func(args ...string) {
		t.Helper()
		cmd := exec.CommandContext(t.Context(), b.rust, append([]string{"issue"}, args...)...)
		cmd.Dir = dir
		cmd.Env = []string{"HOME=" + dir, "YTRACK_HOST=" + srv.URL, "YTRACK_TOKEN=" + fakeToken, "YTRACK_NO_UPDATE_NOTIFIER=1"}
		started := time.Now()
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("%v: %s", err, out)
		}
		used := cmd.ProcessState.SysUsage().(*syscall.Rusage).Maxrss
		t.Logf("%s: %d KiB at most, %s", args[0], used, time.Since(started).Round(time.Millisecond))
		if used > limit {
			t.Errorf("%s held %d KiB, more than %d", args[0], used, limit)
		}
	}
	run("download", "APP-1")
	if fi, err := os.Stat(filepath.Join(dir, "big")); err != nil || fi.Size() != size {
		t.Fatalf("saved %v, %v", fi, err)
	}
	run("attach", "APP-1", "big")
	if received <= size {
		t.Errorf("the server got %d bytes", received)
	}
}
