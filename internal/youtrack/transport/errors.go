package transport

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"strings"
	"time"
)

// APIError is a non-2xx response from YouTrack.
type APIError struct {
	StatusCode int
	Status     string
	// Code and Description are YouTrack's "error" and "error_description".
	Code        string
	Description string
	// Origin, when set, names the host that answered and why it was picked;
	// ytrack sets it when more than one host is logged in.
	Origin *Origin
}

// Origin says which host answered a request and why ytrack picked it.
type Origin struct {
	// Host is the host key, e.g. acme.youtrack.cloud.
	Host string
	// Why completes "chosen ...", e.g. "by --host" or "as the default host".
	Why string
}

// Hint is "; <host> chosen <why>", or "" for a nil Origin. It never names
// another host: an error is not a reason to try one.
func (o *Origin) Hint() string {
	if o == nil {
		return ""
	}
	return fmt.Sprintf("; %s chosen %s", o.Host, o.Why)
}

// HostHint is the Origin's Hint, for messages that already name the host.
func (e *APIError) HostHint() string { return e.Origin.Hint() }

func (e *APIError) Error() string {
	var msg string
	switch {
	case e.Description != "" && e.Code != "" && e.Code != e.Description:
		msg = fmt.Sprintf("%s (%s)", e.Description, e.Code)
	case e.Description != "":
		msg = e.Description
	case e.Code != "":
		msg = e.Code
	default:
		msg = strings.TrimSpace(strings.TrimPrefix(e.Status, fmt.Sprint(e.StatusCode)))
	}
	head := fmt.Sprintf("HTTP %d", e.StatusCode)
	if e.Origin != nil {
		head += fmt.Sprintf(" from %s (chosen %s)", e.Origin.Host, e.Origin.Why)
	}
	if msg != "" {
		head += ": " + msg
	}
	return head
}

// HTTPStatus implements clierr.StatusCoder.
func (e *APIError) HTTPStatus() int { return e.StatusCode }

// CheckResponse returns nil for 2xx responses and an *APIError otherwise. It
// consumes the body of an error response.
func CheckResponse(resp *http.Response) error {
	if resp.StatusCode >= 200 && resp.StatusCode < 300 {
		return nil
	}
	return ParseError(resp.StatusCode, resp.Status, resp.Body)
}

// ParseError builds an *APIError from an error response body.
func ParseError(statusCode int, status string, body io.Reader) *APIError {
	e := &APIError{StatusCode: statusCode, Status: status}
	b, _ := io.ReadAll(io.LimitReader(body, 1<<20))
	var payload struct {
		Error       string `json:"error"`
		Description string `json:"error_description"`
	}
	if json.Unmarshal(b, &payload) == nil {
		e.Code = payload.Error
		e.Description = payload.Description
	}
	return e
}

// TimeoutError is a request that ran out of the client's own timeout
// (YTRACK_TIMEOUT), whether waiting for the response headers or reading the
// body. Go reports that limit in several ways depending on where it struck
// ("timeout awaiting response headers", "Client.Timeout exceeded", a bare
// "context deadline exceeded"); this is the one error for all of them.
type TimeoutError struct {
	// Method and URL name the request; URL has no query string.
	Method, URL string
	// After is the client's timeout.
	After time.Duration
	// Err is the error Go returned.
	Err error
}

func (e *TimeoutError) Error() string {
	return fmt.Sprintf("%s %s: request timed out after %s (YTRACK_TIMEOUT)", e.Method, e.URL, e.After)
}

func (e *TimeoutError) Unwrap() error { return e.Err }

// Timeout implements net.Error's Timeout.
func (e *TimeoutError) Timeout() bool { return true }

// asTimeout returns err as a *TimeoutError when the client's timeout ended
// req, and err unchanged otherwise. A request the caller's own context ended
// (Ctrl-C, a paginated walk's deadline) keeps that context's error.
func (c *Client) asTimeout(req *http.Request, err error) error {
	if err == nil || req.Context().Err() != nil {
		return err
	}
	if _, ok := errors.AsType[*TimeoutError](err); ok {
		return err
	}
	ne, ok := errors.AsType[net.Error](err)
	if !ok || !ne.Timeout() {
		if !errors.Is(err, context.DeadlineExceeded) {
			return err
		}
	}
	return &TimeoutError{Method: req.Method, URL: redactURL(req.URL), After: c.timeout, Err: err}
}
