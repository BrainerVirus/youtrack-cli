package transport

import (
	"context"
	"errors"
	"fmt"
	"time"
)

// WalkFactor bounds a paginated walk: it stops after this many times the
// client's request timeout (10 minutes by default), however fast each page is.
const WalkFactor = 10

// WalkTimeoutError is the error of a paginated walk that ran out of time.
type WalkTimeoutError struct{ After time.Duration }

func (e *WalkTimeoutError) Error() string {
	return fmt.Sprintf("paginated request stopped after %s (%d times the request timeout)", e.After, WalkFactor)
}

// PageFetcher fetches the page of up to top items starting at skip. ctx
// carries the walk's deadline.
type PageFetcher[T any] func(ctx context.Context, skip, top int) ([]T, error)

// Paginate collects items from a YouTrack $skip/$top collection, starting at
// skip with pages of pageSize. A positive limit stops after that many items
// and never asks for more than are still needed; zero fetches everything.
// With a non-nil c, the whole walk is bounded by WalkFactor times c's request
// timeout; each page is still bounded by the timeout itself.
//
// It stops at an empty page, or at a page shorter than both what it asked
// for and the first page: a server may cap $top below the request, so a
// short first page alone does not prove the collection ended.
func Paginate[T any](ctx context.Context, c *Client, skip, pageSize, limit int, fetch PageFetcher[T]) ([]T, error) {
	if c != nil {
		d := WalkFactor * c.timeout
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeoutCause(ctx, d, &WalkTimeoutError{After: d})
		defer cancel()
	}
	all := []T{}
	capSize := pageSize
	for first := true; ; first = false {
		top := pageSize
		if limit > 0 {
			top = min(top, limit-len(all))
		}
		page, err := fetch(ctx, skip, top)
		if err != nil {
			if cause, ok := errors.AsType[*WalkTimeoutError](context.Cause(ctx)); ok {
				return nil, cause
			}
			return nil, err
		}
		all = append(all, page...)
		if limit > 0 && len(all) >= limit {
			return all[:limit], nil
		}
		if len(page) == 0 || (!first && len(page) < min(top, capSize)) {
			return all, nil
		}
		if first {
			capSize = min(top, len(page))
		}
		skip += len(page)
	}
}
