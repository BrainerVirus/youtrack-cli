package transport

import (
	"context"
	"errors"
	"fmt"
	"io"
	"math"
	"math/rand/v2"
	"net"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"
)

const (
	// MaxAttempts is how many times an idempotent request is sent at most.
	MaxAttempts = 3
	// MaxRetryAfter is the longest Retry-After ytrack waits for. A server
	// asking for longer gets no retry: its answer is returned at once.
	MaxRetryAfter = 30 * time.Second
	// retryBase is the first backoff; each retry doubles it, with jitter.
	retryBase = 500 * time.Millisecond
)

// retryable reports whether req may be sent again: a GET or HEAD whose body,
// if any, can be replayed. Writes (POST, PUT, DELETE, ...) are never retried,
// so a lost answer cannot duplicate a work item, comment or command.
func retryable(req *http.Request) bool {
	if req.Method != http.MethodGet && req.Method != http.MethodHead {
		return false
	}
	return req.Body == nil || req.Body == http.NoBody || req.GetBody != nil
}

// retryStatus reports whether a response status is worth another attempt.
func retryStatus(code int) bool {
	switch code {
	case http.StatusTooManyRequests, http.StatusBadGateway, http.StatusServiceUnavailable, http.StatusGatewayTimeout:
		return true
	}
	return false
}

// transientError reports whether err happened before any response, in a way
// another attempt may fix: a refused, reset or timed-out connection, or one
// the server closed before answering. A request that timed out waiting for
// its response is not retried: the server got it and another attempt would
// wait as long again.
func transientError(err error) bool {
	if dnsErr, ok := errors.AsType[*net.DNSError](err); ok {
		return dnsErr.IsTimeout || dnsErr.IsTemporary
	}
	if opErr, ok := errors.AsType[*net.OpError](err); ok {
		return opErr.Op == "dial" || !opErr.Timeout()
	}
	if urlErr, ok := errors.AsType[*url.Error](err); ok && urlErr.Timeout() {
		return false
	}
	return errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF)
}

// retryAfter parses a Retry-After header: delay-seconds or an HTTP date. A
// delay too large for a Duration is the longest Duration; a date in the past
// is no wait. Anything else, a sign included, is not a Retry-After.
func retryAfter(h string, now time.Time) (time.Duration, bool) {
	h = strings.TrimSpace(h)
	if h == "" {
		return 0, false
	}
	if strings.Trim(h, "0123456789") == "" { // delay-seconds: 1*DIGIT
		s, err := strconv.ParseUint(h, 10, 64)
		if err != nil || s > uint64(math.MaxInt64/time.Second) {
			// Too many seconds for a Duration: longer than any cap, never
			// multiplied, so it cannot wrap round to a short wait.
			return math.MaxInt64, true
		}
		return time.Duration(s) * time.Second, true
	}
	t, err := http.ParseTime(h)
	if err != nil {
		return 0, false
	}
	return max(t.Sub(now), 0), true // Sub saturates for far dates
}

// backoff is the wait before retry n (1 for the first): retryBase doubled
// n-1 times, jittered to between half and all of it.
func backoff(n int) time.Duration {
	d := retryBase << (n - 1)
	return d/2 + rand.N(d/2+1) //nolint:gosec // jitter, not a secret
}

// sleepContext waits d or until ctx is done.
func sleepContext(ctx context.Context, d time.Duration) error {
	t := time.NewTimer(d)
	defer t.Stop()
	select {
	case <-t.C:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

// retryWait decides whether the attempt that returned resp or err is retried,
// and after how long. It never retries when the wait and one more attempt
// would pass ctx's deadline.
func (c *Client) retryWait(ctx context.Context, attempt int, resp *http.Response, err error) (time.Duration, string, bool) {
	var wait time.Duration
	var why string
	switch {
	case err != nil:
		if ctx.Err() != nil || !transientError(err) {
			return 0, "", false
		}
		wait, why = backoff(attempt), err.Error()
	case retryStatus(resp.StatusCode):
		why = "HTTP " + strconv.Itoa(resp.StatusCode)
		if ra, ok := retryAfter(resp.Header.Get("Retry-After"), c.now()); ok {
			if ra > MaxRetryAfter {
				return 0, "", false
			}
			wait = ra
		} else {
			wait = backoff(attempt)
		}
	default:
		return 0, "", false
	}
	// No retry the deadline would cut short: the wait and a whole attempt
	// must fit before it.
	if dl, ok := ctx.Deadline(); ok && c.now().Add(wait+c.timeout).After(dl) {
		return 0, "", false
	}
	return wait, why, true
}

// RetryBudget is how long a GET or HEAD with this per-attempt timeout can
// take with all its retries after the default backoffs: MaxAttempts attempts
// and the longest backoff before each retry. A deadline that far away lets
// every retry run; a nearer one (at least timeout away) only drops retries,
// since Do starts no attempt the deadline could cut short.
func RetryBudget(timeout time.Duration) time.Duration {
	d := MaxAttempts * timeout
	for n := 1; n < MaxAttempts; n++ {
		d += retryBase << (n - 1)
	}
	return d
}

// Do sends req as is. Callers inspect the status code themselves; use
// the client's CheckResponse to convert error statuses.
//
// A GET or HEAD is sent up to MaxAttempts times while it fails before a
// response or YouTrack answers 429, 502, 503 or 504, waiting Retry-After
// (up to MaxRetryAfter) or a jittered exponential backoff in between. The
// last attempt's response or error is returned; an error from the client's
// own timeout is a *TimeoutError.
func (c *Client) Do(req *http.Request) (*http.Response, error) {
	if !retryable(req) {
		resp, err := c.http.Do(req)
		return resp, c.asTimeout(req, err)
	}
	ctx := req.Context()
	for attempt := 1; ; attempt++ {
		resp, err := c.http.Do(req)
		if attempt == MaxAttempts {
			return resp, c.asTimeout(req, err)
		}
		wait, why, ok := c.retryWait(ctx, attempt, resp, err)
		if !ok {
			return resp, c.asTimeout(req, err)
		}
		if resp != nil {
			_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 1<<16))
			_ = resp.Body.Close()
		}
		c.logf("* Retrying %s %s in %s (attempt %d of %d): %s\n\n",
			req.Method, redactURL(req.URL), wait.Round(time.Millisecond), attempt+1, MaxAttempts, why)
		if err := c.sleep(ctx, wait); err != nil {
			return nil, err
		}
		if req.GetBody != nil && req.Body != nil && req.Body != http.NoBody {
			body, err := req.GetBody()
			if err != nil {
				return nil, fmt.Errorf("replaying the request body: %w", err)
			}
			req = req.Clone(ctx)
			req.Body = body
		}
	}
}

// logf writes to the debug log, if any, with the token scrubbed.
func (c *Client) logf(format string, args ...any) {
	if c.debug != nil {
		c.debug.write(fmt.Sprintf(format, args...))
	}
}
