package transport

import (
	"bytes"
	"context"
	"errors"
	"io"
	"math"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

// script serves the statuses in order, one per request, then 200 {} for the
// rest, and counts the requests.
type script struct {
	statuses []int
	headers  map[int]http.Header // extra headers by request index (0-based)
	n        atomic.Int32
}

func (s *script) ServeHTTP(w http.ResponseWriter, _ *http.Request) {
	i := int(s.n.Add(1)) - 1
	for k, v := range s.headers[i] {
		w.Header()[k] = v
	}
	if i < len(s.statuses) {
		w.WriteHeader(s.statuses[i])
		_, _ = w.Write([]byte(`{"error":"busy"}`))
		return
	}
	_, _ = w.Write([]byte(`{}`))
}

// sleeps records the waits a client asked for instead of waiting.
type sleeps struct {
	mu sync.Mutex
	d  []time.Duration
}

func (s *sleeps) sleep(_ context.Context, d time.Duration) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.d = append(s.d, d)
	return nil
}

func (s *sleeps) waits() []time.Duration {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]time.Duration(nil), s.d...)
}

func newScripted(t *testing.T, s *script, sl *sleeps, opts Options) *Client {
	t.Helper()
	srv := httptest.NewServer(s)
	t.Cleanup(srv.Close)
	opts.BaseURL = srv.URL
	opts.Token = secret
	opts.Sleep = sl.sleep
	return New(opts)
}

func send(t *testing.T, c *Client, method string) error {
	t.Helper()
	if method == http.MethodGet {
		return c.GetJSON(t.Context(), "/api/x", &map[string]any{})
	}
	return c.SendJSON(t.Context(), method, "/api/x", map[string]any{"a": 1}, nil)
}

func TestRetry(t *testing.T) {
	for _, status := range []int{429, 502, 503, 504} {
		t.Run("given a GET answered "+http.StatusText(status)+" then 200, it succeeds after 2 requests", func(t *testing.T) {
			s := &script{statuses: []int{status}}
			sl := &sleeps{}
			c := newScripted(t, s, sl, Options{})
			if err := send(t, c, http.MethodGet); err != nil {
				t.Fatal(err)
			}
			if got := s.n.Load(); got != 2 {
				t.Errorf("requests = %d, want 2", got)
			}
			if w := sl.waits(); len(w) != 1 || w[0] < retryBase/2 || w[0] > retryBase {
				t.Errorf("waits = %v, want one backoff in [%s, %s]", w, retryBase/2, retryBase)
			}
		})
	}

	t.Run("given a 429 with Retry-After in seconds, it waits that long before retrying", func(t *testing.T) {
		s := &script{statuses: []int{429}, headers: map[int]http.Header{0: {"Retry-After": {"7"}}}}
		sl := &sleeps{}
		c := newScripted(t, s, sl, Options{})
		if err := send(t, c, http.MethodGet); err != nil {
			t.Fatal(err)
		}
		if w := sl.waits(); len(w) != 1 || w[0] != 7*time.Second {
			t.Errorf("waits = %v, want [7s]", w)
		}
	})

	t.Run("given a 503 with Retry-After as an HTTP date, it waits until then", func(t *testing.T) {
		now := time.Date(2026, 12, 10, 12, 0, 0, 0, time.UTC)
		s := &script{statuses: []int{503}, headers: map[int]http.Header{0: {"Retry-After": {now.Add(12 * time.Second).Format(http.TimeFormat)}}}}
		sl := &sleeps{}
		c := newScripted(t, s, sl, Options{Now: func() time.Time { return now }})
		if err := send(t, c, http.MethodGet); err != nil {
			t.Fatal(err)
		}
		if w := sl.waits(); len(w) != 1 || w[0] != 12*time.Second {
			t.Errorf("waits = %v, want [12s]", w)
		}
	})

	for _, ra := range []string{
		"3600",
		"18446744074",          // seconds whose nanoseconds wrap uint64 to about 290ms
		"9223372037",           // seconds whose nanoseconds wrap int64 negative
		"99999999999999999999", // more seconds than any integer holds
		"Fri, 31 Dec 9999 23:59:59 GMT",
	} {
		t.Run("given a Retry-After of "+ra+", beyond the cap, it returns the 429 at once", func(t *testing.T) {
			s := &script{statuses: []int{429}, headers: map[int]http.Header{0: {"Retry-After": {ra}}}}
			sl := &sleeps{}
			c := newScripted(t, s, sl, Options{})
			err := send(t, c, http.MethodGet)
			if apiErr, ok := errors.AsType[*APIError](err); !ok || apiErr.StatusCode != http.StatusTooManyRequests {
				t.Fatalf("err = %v, want HTTP 429", err)
			}
			if got := s.n.Load(); got != 1 || len(sl.waits()) != 0 {
				t.Errorf("requests = %d, waits = %v; want 1 request and no wait", got, sl.waits())
			}
		})
	}

	t.Run("given a Retry-After past the context deadline, it does not wait", func(t *testing.T) {
		s := &script{statuses: []int{503}, headers: map[int]http.Header{0: {"Retry-After": {"20"}}}}
		sl := &sleeps{}
		c := newScripted(t, s, sl, Options{})
		ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
		defer cancel()
		err := c.GetJSON(ctx, "/api/x", &map[string]any{})
		if apiErr, ok := errors.AsType[*APIError](err); !ok || apiErr.StatusCode != http.StatusServiceUnavailable {
			t.Fatalf("err = %v, want HTTP 503", err)
		}
		if got := s.n.Load(); got != 1 {
			t.Errorf("requests = %d, want 1", got)
		}
	})

	t.Run("given a Retry-After that leaves less than the request timeout before the deadline, it does not retry", func(t *testing.T) {
		s := &script{statuses: []int{503}, headers: map[int]http.Header{0: {"Retry-After": {"2"}}}}
		sl := &sleeps{}
		c := newScripted(t, s, sl, Options{Timeout: 4 * time.Second})
		ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
		defer cancel()
		err := c.GetJSON(ctx, "/api/x", &map[string]any{})
		if apiErr, ok := errors.AsType[*APIError](err); !ok || apiErr.StatusCode != http.StatusServiceUnavailable {
			t.Fatalf("err = %v, want HTTP 503", err)
		}
		if got := s.n.Load(); got != 1 || len(sl.waits()) != 0 {
			t.Errorf("requests = %d, waits = %v; want 1 request and no wait", got, sl.waits())
		}
	})

	t.Run("given a GET that keeps failing, it stops after MaxAttempts and reports the last status", func(t *testing.T) {
		s := &script{statuses: []int{503, 502, 504, 503, 503}}
		sl := &sleeps{}
		c := newScripted(t, s, sl, Options{})
		err := send(t, c, http.MethodGet)
		if apiErr, ok := errors.AsType[*APIError](err); !ok || apiErr.StatusCode != http.StatusGatewayTimeout {
			t.Fatalf("err = %v, want the last status, HTTP 504", err)
		}
		if got := s.n.Load(); got != MaxAttempts {
			t.Errorf("requests = %d, want %d", got, MaxAttempts)
		}
		if w := sl.waits(); len(w) != 2 || w[1] < retryBase || w[1] > 2*retryBase {
			t.Errorf("waits = %v, want 2 growing backoffs", w)
		}
	})

	for _, method := range []string{http.MethodPost, http.MethodPut, http.MethodDelete} {
		t.Run("given a "+method+" answered 503, it sends exactly one request", func(t *testing.T) {
			s := &script{statuses: []int{503}}
			sl := &sleeps{}
			c := newScripted(t, s, sl, Options{})
			var err error
			if method == http.MethodDelete {
				err = c.Delete(t.Context(), "/api/x")
			} else {
				err = send(t, c, method)
			}
			if apiErr, ok := errors.AsType[*APIError](err); !ok || apiErr.StatusCode != http.StatusServiceUnavailable {
				t.Fatalf("err = %v, want HTTP 503", err)
			}
			if got := s.n.Load(); got != 1 {
				t.Errorf("requests = %d, want 1: a write is never retried", got)
			}
		})
	}

	t.Run("given a 404, it does not retry", func(t *testing.T) {
		s := &script{statuses: []int{404}}
		sl := &sleeps{}
		c := newScripted(t, s, sl, Options{})
		if err := send(t, c, http.MethodGet); err == nil {
			t.Fatal("want an error")
		}
		if got := s.n.Load(); got != 1 {
			t.Errorf("requests = %d, want 1", got)
		}
	})

	t.Run("given a connection reset before a response, it retries the GET", func(t *testing.T) {
		var n atomic.Int32
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			if n.Add(1) == 1 {
				conn, _, err := w.(http.Hijacker).Hijack()
				if err == nil {
					if tc, ok := conn.(*net.TCPConn); ok {
						_ = tc.SetLinger(0) // RST instead of FIN
					}
					_ = conn.Close()
				}
				return
			}
			_, _ = w.Write([]byte(`{}`))
		}))
		defer srv.Close()
		sl := &sleeps{}
		c := New(Options{BaseURL: srv.URL, Sleep: sl.sleep})
		if err := c.GetJSON(t.Context(), "/api/x", &map[string]any{}); err != nil {
			t.Fatal(err)
		}
		if got := n.Load(); got != 2 {
			t.Errorf("requests = %d, want 2", got)
		}
	})

	t.Run("given --debug, it logs each retry with the token redacted", func(t *testing.T) {
		s := &script{statuses: []int{503}}
		sl := &sleeps{}
		var log bytes.Buffer
		c := newScripted(t, s, sl, Options{DebugLog: &log})
		if err := c.GetJSON(t.Context(), "/api/x?token="+secret, &map[string]any{}); err != nil {
			t.Fatal(err)
		}
		out := log.String()
		if !strings.Contains(out, "* Retrying GET ") || !strings.Contains(out, "(attempt 2 of 3): HTTP 503") {
			t.Errorf("log lacks the retry:\n%s", out)
		}
		if strings.Contains(out, secret) {
			t.Errorf("log leaks the token:\n%s", out)
		}
	})

	t.Run("given a context cancelled during the backoff, it stops waiting", func(t *testing.T) {
		s := &script{statuses: []int{503, 503}}
		ctx, cancel := context.WithCancel(t.Context())
		srv := httptest.NewServer(s)
		defer srv.Close()
		c := New(Options{BaseURL: srv.URL, Sleep: func(ctx context.Context, _ time.Duration) error {
			cancel()
			return sleepContext(ctx, time.Hour)
		}})
		err := c.GetJSON(ctx, "/api/x", &map[string]any{})
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("err = %v, want context.Canceled", err)
		}
		if got := s.n.Load(); got != 1 {
			t.Errorf("requests = %d, want 1", got)
		}
	})
}

func TestTimeout(t *testing.T) {
	t.Run("given a server that never answers, a GET fails within the timeout and is not retried", func(t *testing.T) {
		var n atomic.Int32
		srv := httptest.NewServer(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) {
			n.Add(1)
			<-r.Context().Done()
		}))
		defer srv.Close()
		c := New(Options{BaseURL: srv.URL, Timeout: 200 * time.Millisecond})
		start := time.Now()
		err := c.GetJSON(t.Context(), "/api/x", &map[string]any{})
		if err == nil {
			t.Fatal("want a timeout error")
		}
		if te, ok := errors.AsType[*TimeoutError](err); !ok || te.After != 200*time.Millisecond {
			t.Errorf("err = %v, want a *TimeoutError after 200ms", err)
		}
		if want := "request timed out after 200ms (YTRACK_TIMEOUT)"; !strings.Contains(err.Error(), want) {
			t.Errorf("err = %q, want it to contain %q", err, want)
		}
		if el := time.Since(start); el > 2*time.Second {
			t.Errorf("took %s, want about 200ms", el)
		}
		if got := n.Load(); got != 1 {
			t.Errorf("requests = %d, want 1", got)
		}
	})

	t.Run("given a server that never answers a POST, it fails with the same timeout error", func(t *testing.T) {
		srv := httptest.NewServer(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) {
			_, _ = io.Copy(io.Discard, r.Body) // the server notices the client leave only once the body is read
			<-r.Context().Done()
		}))
		defer srv.Close()
		c := New(Options{BaseURL: srv.URL, Timeout: 100 * time.Millisecond})
		err := c.SendJSON(t.Context(), http.MethodPost, "/api/x", map[string]any{"a": 1}, nil)
		if te, ok := errors.AsType[*TimeoutError](err); !ok || te.After != 100*time.Millisecond {
			t.Errorf("err = %v, want a *TimeoutError after 100ms", err)
		}
	})

	t.Run("given a response body that stops halfway, it fails with the same timeout error", func(t *testing.T) {
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			_, _ = w.Write([]byte(`{"a":`))
			w.(http.Flusher).Flush()
			<-r.Context().Done()
		}))
		defer srv.Close()
		c := New(Options{BaseURL: srv.URL, Timeout: 100 * time.Millisecond})
		err := c.GetJSON(t.Context(), "/api/x", &map[string]any{})
		if te, ok := errors.AsType[*TimeoutError](err); !ok || te.After != 100*time.Millisecond {
			t.Errorf("err = %v, want a *TimeoutError after 100ms", err)
		}
	})

	t.Run("given the caller's own deadline ends the request first, it is not reported as YTRACK_TIMEOUT", func(t *testing.T) {
		srv := httptest.NewServer(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) { <-r.Context().Done() }))
		defer srv.Close()
		c := New(Options{BaseURL: srv.URL, Timeout: time.Minute})
		ctx, cancel := context.WithTimeout(t.Context(), 50*time.Millisecond)
		defer cancel()
		err := c.GetJSON(ctx, "/api/x", &map[string]any{})
		if _, ok := errors.AsType[*TimeoutError](err); ok || !errors.Is(err, context.DeadlineExceeded) {
			t.Errorf("err = %v, want the caller's context.DeadlineExceeded", err)
		}
	})

	t.Run("given a slow paginated walk, it stops after WalkFactor request timeouts", func(t *testing.T) {
		c := New(Options{BaseURL: "http://127.0.0.1:1", Timeout: 20 * time.Millisecond})
		start := time.Now()
		_, err := Paginate(t.Context(), c, 0, 1, 0, func(ctx context.Context, skip, _ int) ([]int, error) {
			select { // each page takes 15ms, inside the per-request timeout
			case <-time.After(15 * time.Millisecond):
				return []int{skip}, nil
			case <-ctx.Done():
				return nil, ctx.Err()
			}
		})
		if _, ok := errors.AsType[*WalkTimeoutError](err); !ok {
			t.Fatalf("err = %v, want a *WalkTimeoutError", err)
		}
		if el := time.Since(start); el < WalkFactor*20*time.Millisecond || el > 2*time.Second {
			t.Errorf("stopped after %s, want about %s", el, WalkFactor*20*time.Millisecond)
		}
	})
}

func TestRetryAfter(t *testing.T) {
	now := time.Date(2026, 12, 10, 12, 0, 0, 0, time.UTC)
	tests := []struct {
		in   string
		want time.Duration
		ok   bool
	}{
		{"0", 0, true},
		{"5", 5 * time.Second, true},
		{now.Add(time.Minute).Format(http.TimeFormat), time.Minute, true},
		{now.Add(-time.Minute).Format(http.TimeFormat), 0, true},
		{"Mon, 01 Jan 0001 00:00:00 GMT", 0, true},
		{"Fri, 31 Dec 9999 23:59:59 GMT", math.MaxInt64, true},
		{"18446744074", math.MaxInt64, true},
		{"9223372037", math.MaxInt64, true},
		{"99999999999999999999", math.MaxInt64, true},
		{"30", MaxRetryAfter, true},
		{"", 0, false},
		{"-1", 0, false},
		{"-99999999999999999999", 0, false},
		{"+5", 0, false},
		{"5s", 0, false},
		{"soon", 0, false},
	}
	for _, tt := range tests {
		got, ok := retryAfter(tt.in, now)
		if got != tt.want || ok != tt.ok {
			t.Errorf("retryAfter(%q) = %s, %v; want %s, %v", tt.in, got, ok, tt.want, tt.ok)
		}
	}
}
