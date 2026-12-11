// Package update finds ytrack releases on GitHub, compares versions, keeps
// the once-a-day update check state, and tells which package manager owns
// an installed binary.
package update

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"regexp"
	"strconv"
	"strings"
	"time"
)

const (
	// Repo is the GitHub repository that publishes ytrack releases.
	Repo = "BrainerVirus/youtrack-cli"
	// DefaultAPIURL is the GitHub REST API root.
	DefaultAPIURL = "https://api.github.com"
	// DefaultWebURL is the GitHub web root: its releases pages are the
	// fallback when the REST API is rate-limited.
	DefaultWebURL = "https://github.com"

	maxReleaseJSON = 1 << 20
)

// ErrReleaseNotFound is returned when the requested release does not exist.
var ErrReleaseNotFound = errors.New("release not found")

// Release is a published GitHub release.
type Release struct {
	Tag        string `json:"tag_name"`
	URL        string `json:"html_url"`
	Prerelease bool   `json:"prerelease"`
	Draft      bool   `json:"draft"`
	// PublishedAt is when the release was published; the background upgrade
	// waits SoakPeriod after it.
	PublishedAt time.Time `json:"published_at"`
	Assets      []Asset   `json:"assets"`

	// downloadBase is set on a release read from the github.com releases
	// page instead of the API: it lists no assets, so Asset names any file
	// under this release download URL, and it has no publication time.
	downloadBase string
}

// Asset is a file attached to a release.
type Asset struct {
	Name string `json:"name"`
	URL  string `json:"browser_download_url"`
	// APIURL is the asset's REST API URL: with Accept application/octet-stream
	// it serves the same bytes when the download CDN fails.
	APIURL string `json:"url"`
	Size   int64  `json:"size"`
}

// Version returns the tag without its leading "v".
func (r *Release) Version() string { return strings.TrimPrefix(r.Tag, "v") }

// FromWeb reports whether r was read from the github.com releases page
// because the REST API was rate-limited: its assets are not listed and its
// publication time is unknown.
func (r *Release) FromWeb() bool { return r.downloadBase != "" }

// Asset returns the asset called name, or nil. A release FromWeb returns
// every name at its release download URL; whether the file exists shows when
// it is fetched.
func (r *Release) Asset(name string) *Asset {
	for i := range r.Assets {
		if r.Assets[i].Name == name {
			return &r.Assets[i]
		}
	}
	if r.downloadBase != "" {
		return &Asset{Name: name, URL: r.downloadBase + url.PathEscape(name)}
	}
	return nil
}

// Client reads releases from the GitHub REST API, with a token when Token
// gives one. When the API answers that its rate limit is spent, it reads the
// release from the github.com releases page instead (see Latest and Tag).
type Client struct {
	HTTP   *http.Client
	APIURL string // DefaultAPIURL when empty
	// WebURL is the web root of the releases page fallback; when empty,
	// DefaultWebURL with the default APIURL and no fallback with another.
	WebURL     string
	UserAgent  string
	Repository string // Repo when empty
	// Token returns the token for APIURL (DefaultToken or EnvToken); nil or
	// "" asks unauthenticated. It is sent over https to APIURL's host only.
	Token func(ctx context.Context) string
}

// RateLimitError is the REST API refusing a request because its rate limit
// is spent, until Reset (zero when GitHub did not say).
type RateLimitError struct {
	Reset time.Time
}

func (e *RateLimitError) Error() string {
	until := ""
	if !e.Reset.IsZero() {
		until = " until " + e.Reset.Local().Format("15:04")
	}
	return "GitHub's API is rate-limited" + until + "; set " + TokenEnv + " (or log in with gh) and retry"
}

// Latest returns the newest release that is neither a draft nor a
// prerelease. When the API is rate-limited, the tag comes from where
// github.com/<repo>/releases/latest redirects, and the release is FromWeb.
func (c *Client) Latest(ctx context.Context) (*Release, error) {
	rel, err := c.get(ctx, "releases/latest")
	var rl *RateLimitError
	if !errors.As(err, &rl) {
		return rel, err
	}
	tag, werr := c.latestTag(ctx)
	return c.fallback(rl, tag, werr)
}

// Tag returns the release for tag (with or without the leading "v"). When
// the API is rate-limited, the release page only confirms that tag exists,
// and the release is FromWeb.
func (c *Client) Tag(ctx context.Context, tag string) (*Release, error) {
	if !strings.HasPrefix(tag, "v") {
		tag = "v" + tag
	}
	rel, err := c.get(ctx, "releases/tags/"+url.PathEscape(tag))
	var rl *RateLimitError
	if !errors.As(err, &rl) {
		return rel, err
	}
	return c.fallback(rl, tag, c.tagExists(ctx, tag))
}

// fallback is the release the releases page gave after the API answered rl,
// or the error: ErrReleaseNotFound as is, anything else wrapped around rl.
func (c *Client) fallback(rl *RateLimitError, tag string, werr error) (*Release, error) {
	switch {
	case errors.Is(werr, errNoWebURL):
		return nil, fmt.Errorf("checking releases: %w", rl)
	case errors.Is(werr, ErrReleaseNotFound):
		return nil, werr
	case werr != nil:
		return nil, fmt.Errorf("checking releases: %w (the releases page failed too: %w)", rl, werr)
	}
	web, _ := c.webURL()
	base := web + "/" + c.repo() + "/releases/"
	return &Release{
		Tag:          tag,
		URL:          base + "tag/" + url.PathEscape(tag),
		downloadBase: base + "download/" + url.PathEscape(tag) + "/",
	}, nil
}

func (c *Client) apiURL() string {
	if c.APIURL == "" {
		return DefaultAPIURL
	}
	return c.APIURL
}

func (c *Client) repo() string {
	if c.Repository == "" {
		return Repo
	}
	return c.Repository
}

// errNoWebURL is the releases page fallback of a Client with a custom
// APIURL and no WebURL: it never guesses github.com for another server.
var errNoWebURL = errors.New("no releases page for this API root")

func (c *Client) webURL() (string, error) {
	switch {
	case c.WebURL != "":
		return strings.TrimSuffix(c.WebURL, "/"), nil
	case c.APIURL == "" || c.APIURL == DefaultAPIURL:
		return DefaultWebURL, nil
	}
	return "", errNoWebURL
}

func (c *Client) httpClient() *http.Client {
	if c.HTTP == nil {
		return http.DefaultClient
	}
	return c.HTTP
}

func (c *Client) get(ctx context.Context, path string) (*Release, error) {
	u := strings.TrimSuffix(c.apiURL(), "/") + "/repos/" + c.repo() + "/" + path
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, u, http.NoBody)
	if err != nil {
		return nil, err
	}
	req.Header.Set("Accept", "application/vnd.github+json")
	req.Header.Set("X-GitHub-Api-Version", "2022-11-28")
	if c.UserAgent != "" {
		req.Header.Set("User-Agent", c.UserAgent)
	}
	Authorize(ctx, req, c.Token, c.apiURL())
	resp, err := HTTPSOnly(DropAuthOffHost(c.httpClient())).Do(req)
	if err != nil {
		if errors.Is(err, ErrOffHTTPS) {
			return nil, fmt.Errorf("checking releases: the API redirected off https: %w", ErrOffHTTPS)
		}
		return nil, fmt.Errorf("checking releases: %w", err)
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode == http.StatusNotFound {
		return nil, ErrReleaseNotFound
	}
	if rl := rateLimited(resp, time.Now()); rl != nil {
		return nil, rl
	}
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("checking releases: GitHub answered HTTP %d", resp.StatusCode)
	}
	var rel Release
	if err := json.NewDecoder(io.LimitReader(resp.Body, maxReleaseJSON)).Decode(&rel); err != nil {
		return nil, fmt.Errorf("checking releases: %w", err)
	}
	if rel.Tag == "" {
		return nil, errors.New("checking releases: the answer has no tag")
	}
	return &rel, nil
}

// rateLimited returns the RateLimitError resp is, or nil: HTTP 403 or 429
// with no requests left (X-RateLimit-Remaining 0), a Retry-After, or a body
// naming a (secondary) rate limit. It reads a little of a 403 or 429 body.
func rateLimited(resp *http.Response, now time.Time) *RateLimitError {
	if resp.StatusCode != http.StatusForbidden && resp.StatusCode != http.StatusTooManyRequests {
		return nil
	}
	body, _ := io.ReadAll(io.LimitReader(resp.Body, 4<<10))
	h := resp.Header
	exhausted := h.Get("X-RateLimit-Remaining") == "0"
	if !exhausted && h.Get("Retry-After") == "" && !strings.Contains(strings.ToLower(string(body)), "rate limit") {
		return nil
	}
	rl := &RateLimitError{}
	if s, err := strconv.ParseInt(h.Get("Retry-After"), 10, 64); err == nil && s >= 0 {
		rl.Reset = now.Add(time.Duration(s) * time.Second)
	} else if r, err := strconv.ParseInt(h.Get("X-RateLimit-Reset"), 10, 64); err == nil && exhausted {
		rl.Reset = time.Unix(r, 0)
	}
	return rl
}

// releaseTag is the form of a ytrack release tag.
var releaseTag = regexp.MustCompile(`^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$`)

// latestTag reads the latest release's tag from the Location that
// <web>/<repo>/releases/latest redirects to (<web>/<repo>/releases/tag/<tag>),
// without following it: no HTML is downloaded. A redirect to the releases
// list (no release yet) is ErrReleaseNotFound; one off https, to another
// host or repository, or to a tag that is not a release version is refused.
func (c *Client) latestTag(ctx context.Context) (string, error) {
	web, err := c.webURL()
	if err != nil {
		return "", err
	}
	u := web + "/" + c.repo() + "/releases/latest"
	req, err := c.webRequest(ctx, http.MethodGet, u)
	if err != nil {
		return "", err
	}
	hc := *c.httpClient()
	hc.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	resp, err := hc.Do(req)
	if err != nil {
		return "", err
	}
	_ = resp.Body.Close()
	switch {
	case resp.StatusCode == http.StatusNotFound:
		return "", ErrReleaseNotFound
	case resp.StatusCode < 300 || resp.StatusCode > 399:
		return "", fmt.Errorf("%s: HTTP %d, not a redirect", u, resp.StatusCode)
	}
	loc, err := resp.Location()
	if err != nil {
		return "", fmt.Errorf("%s: %w", u, err)
	}
	if loc.Scheme != "https" || !strings.EqualFold(loc.Host, req.URL.Host) {
		return "", fmt.Errorf("%s redirected off %s", u, req.URL.Host)
	}
	if strings.EqualFold(strings.TrimSuffix(loc.Path, "/"), "/"+c.repo()+"/releases") {
		return "", ErrReleaseNotFound
	}
	prefix := "/" + c.repo() + "/releases/tag/"
	if len(loc.Path) < len(prefix) || !strings.EqualFold(loc.Path[:len(prefix)], prefix) {
		return "", fmt.Errorf("%s redirected to another repository", u)
	}
	tag := loc.Path[len(prefix):]
	if !releaseTag.MatchString(tag) {
		return "", fmt.Errorf("%s redirected to %q, not a release tag", u, tag)
	}
	return tag, nil
}

// tagExists asks the web root whether release tag exists (HEAD of its page).
func (c *Client) tagExists(ctx context.Context, tag string) error {
	web, err := c.webURL()
	if err != nil {
		return err
	}
	u := web + "/" + c.repo() + "/releases/tag/" + url.PathEscape(tag)
	req, err := c.webRequest(ctx, http.MethodHead, u)
	if err != nil {
		return err
	}
	resp, err := HTTPSOnly(c.httpClient()).Do(req)
	if err != nil {
		return err
	}
	_ = resp.Body.Close()
	switch resp.StatusCode {
	case http.StatusOK:
		return nil
	case http.StatusNotFound:
		return ErrReleaseNotFound
	}
	return fmt.Errorf("%s: HTTP %d", u, resp.StatusCode)
}

// webRequest is an https request to a github.com page; it never carries the
// token.
func (c *Client) webRequest(ctx context.Context, method, u string) (*http.Request, error) {
	req, err := http.NewRequestWithContext(ctx, method, u, http.NoBody)
	if err != nil {
		return nil, err
	}
	if req.URL.Scheme != "https" {
		return nil, fmt.Errorf("%s is not https", u)
	}
	if c.UserAgent != "" {
		req.Header.Set("User-Agent", c.UserAgent)
	}
	return req, nil
}
