package root_test

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
)

// server starts a fake YouTrack that answers with handle, counts requests,
// and points YTRACK_HOST and YTRACK_TOKEN at it.
func server(t *testing.T, handle func(n int32, w http.ResponseWriter, r *http.Request)) (*cmdtest.Env, *atomic.Int32) {
	t.Helper()
	env := cmdtest.New(t)
	var n atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		handle(n.Add(1), w, r)
	}))
	t.Cleanup(srv.Close)
	t.Setenv("YTRACK_HOST", srv.URL)
	t.Setenv("YTRACK_TOKEN", "perm-dGVzdA==.dGVzdA==.t0k3n")
	return env, &n
}

func hang(_ int32, _ http.ResponseWriter, r *http.Request) { <-r.Context().Done() }

func TestReliability(t *testing.T) {
	t.Run("given a GET answered 503 then 200, it succeeds after 2 requests", func(t *testing.T) {
		env, n := server(t, func(n int32, w http.ResponseWriter, _ *http.Request) {
			if n == 1 {
				w.WriteHeader(http.StatusServiceUnavailable)
				return
			}
			_, _ = w.Write([]byte(`{"login":"jdoe"}`))
		})
		if code := env.Run("api", "/users/me"); code != 0 {
			t.Fatalf("exit %d: %s", code, env.Stderr)
		}
		if got := n.Load(); got != 2 {
			t.Errorf("requests = %d, want 2", got)
		}
	})

	t.Run("given a POST answered 503, it sends one request and exits 1 with the status", func(t *testing.T) {
		env, n := server(t, func(_ int32, w http.ResponseWriter, _ *http.Request) {
			w.WriteHeader(http.StatusServiceUnavailable)
		})
		if code := env.Run("api", "-X", "POST", "/issues/APP-1/timeTracking/workItems", "-f", "text=x"); code != 1 {
			t.Fatalf("exit %d, want 1: %s", code, env.Stderr)
		}
		if got := n.Load(); got != 1 {
			t.Errorf("requests = %d, want 1: a write is never retried", got)
		}
		if !strings.Contains(env.Stderr.String(), "HTTP 503") {
			t.Errorf("stderr = %q, want HTTP 503", env.Stderr)
		}
	})

	t.Run("given YTRACK_TIMEOUT=300ms and a server that never answers, it fails within about that time", func(t *testing.T) {
		env, n := server(t, hang)
		t.Setenv("YTRACK_TIMEOUT", "300ms")
		start := time.Now()
		if code := env.Run("api", "/users/me"); code != 1 {
			t.Fatalf("exit %d, want 1: %s", code, env.Stderr)
		}
		if el := time.Since(start); el > 5*time.Second {
			t.Errorf("took %s, want about 300ms", el)
		}
		if !strings.Contains(env.Stderr.String(), "Timeout") && !strings.Contains(env.Stderr.String(), "timeout") {
			t.Errorf("stderr = %q, want a timeout", env.Stderr)
		}
		if got := n.Load(); got != 1 {
			t.Errorf("requests = %d, want 1", got)
		}
	})

	t.Run("given an invalid YTRACK_TIMEOUT, it warns and uses the default", func(t *testing.T) {
		env, _ := server(t, func(_ int32, w http.ResponseWriter, _ *http.Request) {
			_, _ = w.Write([]byte(`{"login":"jdoe"}`))
		})
		t.Setenv("YTRACK_TIMEOUT", "soon")
		if code := env.Run("api", "/users/me"); code != 0 {
			t.Fatalf("exit %d: %s", code, env.Stderr)
		}
		if !strings.Contains(env.Stderr.String(), `ignoring YTRACK_TIMEOUT="soon"`) {
			t.Errorf("stderr = %q, want a warning", env.Stderr)
		}
	})

	t.Run("given Ctrl-C while a request is in flight, it stops the request, prints cancelled and exits 2", func(t *testing.T) {
		started := make(chan struct{}, 1)
		env, _ := server(t, func(_ int32, _ http.ResponseWriter, r *http.Request) {
			started <- struct{}{}
			<-r.Context().Done()
		})
		ctx, cancel := context.WithCancel(t.Context())
		go func() {
			<-started
			cancel() // what the root's signal.NotifyContext does on SIGINT
		}()
		start := time.Now()
		if code := env.RunContext(ctx, "issue", "list"); code != 2 {
			t.Fatalf("exit %d, want 2: %s", code, env.Stderr)
		}
		if el := time.Since(start); el > 5*time.Second {
			t.Errorf("took %s to stop", el)
		}
		if got := strings.TrimSpace(env.Stderr.String()); got != "cancelled" {
			t.Errorf("stderr = %q, want cancelled", got)
		}
	})
}
