package update

import (
	"context"
	"errors"
	"net/http"
	"net/url"
	"strings"
)

// ErrOffHTTPS is a redirect hop that left https, refused before it was
// followed.
var ErrOffHTTPS = errors.New("redirect off https")

// HTTPSOnly is hc (or the default client) refusing every redirect hop that
// leaves https, before it is followed: checking only the final URL let a
// chain through https -> http -> https, with the middle hop in the clear.
func HTTPSOnly(hc *http.Client) *http.Client {
	return withRedirectCheck(hc, func(req *http.Request, _ []*http.Request) error {
		if req.URL.Scheme != "https" {
			return ErrOffHTTPS
		}
		return nil
	})
}

// DropAuthOffHost is hc (or the default client) removing the Authorization
// header from every redirect hop to another host than the first request's,
// port included: GitHub redirects API asset downloads to its object storage,
// which must never see the token.
func DropAuthOffHost(hc *http.Client) *http.Client {
	return withRedirectCheck(hc, func(req *http.Request, via []*http.Request) error {
		if len(via) > 0 && !strings.EqualFold(req.URL.Host, via[0].URL.Host) {
			req.Header.Del("Authorization")
		}
		return nil
	})
}

// withRedirectCheck is a copy of hc that runs check on every redirect hop
// before hc's own CheckRedirect (or the default limit of 10 hops).
func withRedirectCheck(hc *http.Client, check func(*http.Request, []*http.Request) error) *http.Client {
	if hc == nil {
		hc = http.DefaultClient
	}
	c := *hc
	next := hc.CheckRedirect
	c.CheckRedirect = func(req *http.Request, via []*http.Request) error {
		if err := check(req, via); err != nil {
			return err
		}
		if next != nil {
			return next(req, via)
		}
		if len(via) >= 10 {
			return errors.New("stopped after 10 redirects")
		}
		return nil
	}
	return &c
}

// Authorize puts the token on req when req goes over https to the host of
// the REST API root apiURL; any other request (release downloads, github.com
// pages, the object storage, plain http) never carries it.
func Authorize(ctx context.Context, req *http.Request, token func(context.Context) string, apiURL string) {
	if token == nil || req.URL.Scheme != "https" {
		return
	}
	api, err := url.Parse(apiURL)
	if err != nil || api.Scheme != "https" || !strings.EqualFold(req.URL.Host, api.Host) {
		return
	}
	if t := token(ctx); t != "" {
		req.Header.Set("Authorization", "Bearer "+t)
	}
}
