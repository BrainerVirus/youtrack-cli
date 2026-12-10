package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strconv"
	"strings"
	"time"
	"unicode"
)

// endpoints are the upstream APIs; tests point them at httptest servers.
type endpoints struct {
	GoDL      string // https://go.dev/dl/?mode=json
	JetBrains string // the JetBrains product releases API, YouTrack's latest release
	Proxy     string // https://proxy.golang.org
	GitHub    string // https://api.github.com
	OpenAPI   string // youtrack.jetbrains.com's REST API description
	// GitHubToken, when set, lifts the unauthenticated rate limit.
	GitHubToken string
	Client      *http.Client
}

func defaultEndpoints(token string) endpoints {
	return endpoints{
		GoDL:        "https://go.dev/dl/?mode=json",
		JetBrains:   "https://data.services.jetbrains.com/products/releases?code=YTD&latest=true&type=release",
		Proxy:       "https://proxy.golang.org",
		GitHub:      "https://api.github.com",
		OpenAPI:     "https://youtrack.jetbrains.com/api/openapi.json",
		GitHubToken: token,
		Client:      &http.Client{Timeout: 60 * time.Second},
	}
}

// errNotFound is a 404 or 410: the proxy's answer for a module that does
// not exist.
var errNotFound = errors.New("not found")

// maxBody bounds a response; the OpenAPI description is a few MB.
const maxBody = 64 << 20

func (e endpoints) get(ctx context.Context, url string, github bool) ([]byte, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, http.NoBody)
	if err != nil {
		return nil, err
	}
	req.Header.Set("User-Agent", "ytrack-upstream")
	if github {
		req.Header.Set("Accept", "application/vnd.github+json")
		if e.GitHubToken != "" {
			req.Header.Set("Authorization", "Bearer "+e.GitHubToken)
		}
	}
	resp, err := e.Client.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode == http.StatusNotFound || resp.StatusCode == http.StatusGone {
		return nil, fmt.Errorf("GET %s: %w", url, errNotFound)
	}
	if resp.StatusCode != http.StatusOK {
		b, _ := io.ReadAll(io.LimitReader(resp.Body, 512))
		return nil, fmt.Errorf("GET %s: %s: %s", url, resp.Status, strings.TrimSpace(string(b)))
	}
	return io.ReadAll(io.LimitReader(resp.Body, maxBody))
}

func (e endpoints) getJSON(ctx context.Context, url string, github bool, out any) error {
	b, err := e.get(ctx, url, github)
	if err != nil {
		return err
	}
	if err := json.Unmarshal(b, out); err != nil {
		return fmt.Errorf("GET %s: %w", url, err)
	}
	return nil
}

// release is one upstream release.
type release struct {
	Version string `json:"version"`
	URL     string `json:"url,omitempty"`
	Notes   string `json:"notes,omitempty"`
	// YouTrack only.
	Build string `json:"build,omitempty"`
	Date  string `json:"date,omitempty"`
	Image string `json:"image,omitempty"`
}

// goReleases lists the stable Go releases.
func (e endpoints) goReleases(ctx context.Context) ([]release, error) {
	var body []struct {
		Version string `json:"version"`
		Stable  bool   `json:"stable"`
	}
	if err := e.getJSON(ctx, e.GoDL, false, &body); err != nil {
		return nil, err
	}
	var out []release
	for _, r := range body {
		if r.Stable {
			v := strings.TrimPrefix(r.Version, "go")
			out = append(out, release{Version: v, URL: "https://go.dev/doc/devel/release#go" + v})
		}
	}
	return out, nil
}

// youtrackRelease is the latest YouTrack Server release; YouTrack Cloud
// runs the same line or a newer one.
func (e endpoints) youtrackRelease(ctx context.Context) (release, error) {
	var body map[string][]struct {
		Version   string `json:"majorVersion"`
		Build     string `json:"build"`
		Date      string `json:"date"`
		NotesLink string `json:"notesLink"`
		Downloads struct {
			Linux struct {
				Link string `json:"link"`
			} `json:"imagelinux"`
		} `json:"downloads"`
	}
	if err := e.getJSON(ctx, e.JetBrains, false, &body); err != nil {
		return release{}, err
	}
	rs := body["YTD"]
	if len(rs) == 0 {
		return release{}, errors.New("the JetBrains releases API lists no YouTrack release")
	}
	r := rs[0]
	return release{
		Version: r.Version, Build: r.Build, Date: r.Date,
		URL: r.NotesLink, Image: r.Downloads.Linux.Link,
	}, nil
}

// nextMajorPath is the module path of the major after path's: a /vN
// suffix goes up by one, a v1 module (no suffix) gets /v2. A v0 module has
// no next major path (v1 keeps the path, and Dependabot proposes it).
func nextMajorPath(path, ver string) (string, int, bool) {
	if i := strings.LastIndex(path, "/v"); i > 0 {
		if n, err := strconv.Atoi(path[i+2:]); err == nil && n >= 2 {
			return path[:i] + "/v" + strconv.Itoa(n+1), n + 1, true
		}
	}
	if v, ok := parseVersion(ver); ok && v.major() >= 1 {
		return path + "/v2", 2, true
	}
	return "", 0, false
}

// escapePath encodes a module path for the proxy: an upper-case letter
// becomes '!' and its lower case.
func escapePath(path string) string {
	var b strings.Builder
	for _, r := range path {
		if unicode.IsUpper(r) {
			b.WriteByte('!')
			r = unicode.ToLower(r)
		}
		b.WriteRune(r)
	}
	return b.String()
}

// moduleMajor returns the latest release of the major after the module's
// current one, or ok=false when that major does not exist.
func (e endpoints) moduleMajor(ctx context.Context, path, ver string) (rel release, next string, ok bool, err error) {
	next, _, has := nextMajorPath(path, ver)
	if !has {
		return release{}, "", false, nil
	}
	var body struct {
		Version string `json:"Version"`
	}
	err = e.getJSON(ctx, e.Proxy+"/"+escapePath(next)+"/@latest", false, &body)
	if errors.Is(err, errNotFound) {
		return release{}, next, false, nil
	}
	if err != nil {
		return release{}, next, false, err
	}
	return release{Version: body.Version, URL: "https://pkg.go.dev/" + next + "@" + body.Version}, next, true, nil
}

// githubReleases lists a repository's published, non-prerelease releases.
func (e endpoints) githubReleases(ctx context.Context, repo string) ([]release, error) {
	var body []struct {
		TagName    string `json:"tag_name"`
		HTMLURL    string `json:"html_url"`
		Body       string `json:"body"`
		Draft      bool   `json:"draft"`
		Prerelease bool   `json:"prerelease"`
	}
	if err := e.getJSON(ctx, e.GitHub+"/repos/"+repo+"/releases?per_page=30", true, &body); err != nil {
		return nil, err
	}
	var out []release
	for _, r := range body {
		if !r.Draft && !r.Prerelease {
			out = append(out, release{Version: r.TagName, URL: r.HTMLURL, Notes: r.Body})
		}
	}
	return out, nil
}
