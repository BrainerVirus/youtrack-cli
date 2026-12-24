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
	"sync/atomic"
	"testing"
	"time"
)

// TestParityReadMemory moves a file of 200 MB each way and checks that the Rust
// build never holds much of it.
func TestParityReadMemory(t *testing.T) {
	b := builds(t)
	const size, limit = 200 << 20, 40 << 10 // bytes, KiB
	block := bytes.Repeat([]byte("0123456789abcdef"), 1<<12)
	// What the kernel reports after the exit includes the test's own memory
	// from before the exec, so the server looks while the command waits.
	var received, pid, peak atomic.Int64
	look := func() {
		status, _ := os.ReadFile(fmt.Sprintf("/proc/%d/status", pid.Load()))
		_, after, _ := strings.Cut(string(status), "VmHWM:")
		var used int64
		_, _ = fmt.Sscan(after, &used)
		peak.Store(used)
	}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPost:
			n, _ := io.Copy(io.Discard, r.Body)
			received.Store(n)
			look()
			_, _ = io.WriteString(w, "[]")
		case strings.HasSuffix(r.URL.Path, "/attachments"):
			if r.URL.Query().Get("$skip") == "0" {
				_, _ = io.WriteString(w, `[{"id":"8-1","name":"big","url":"/big"}]`)
				return
			}
			_, _ = io.WriteString(w, "[]")
		default:
			w.Header().Set("Content-Length", fmt.Sprint(size))
			for range size/len(block) - 1 {
				_, _ = w.Write(block)
			}
			look()
			_, _ = w.Write(block)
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
		var out bytes.Buffer
		cmd.Stdout, cmd.Stderr = &out, &out
		peak.Store(0)
		if err := cmd.Start(); err != nil {
			t.Fatal(err)
		}
		pid.Store(int64(cmd.Process.Pid))
		if err := cmd.Wait(); err != nil {
			t.Fatalf("%v: %s", err, &out)
		}
		used := peak.Load()
		t.Logf("%s: %d KiB at most, %s", args[0], used, time.Since(started).Round(time.Millisecond))
		if used == 0 || used > limit {
			t.Errorf("%s held %d KiB, more than %d", args[0], used, limit)
		}
	}
	run("download", "APP-1")
	if fi, err := os.Stat(filepath.Join(dir, "big")); err != nil || fi.Size() != size {
		t.Fatalf("saved %v, %v", fi, err)
	}
	run("attach", "APP-1", "big")
	if n := received.Load(); n <= size {
		t.Errorf("the server got %d bytes", n)
	}
}
