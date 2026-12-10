package main

import (
	"context"
	"net/http"
	"net/http/httptest"
	"reflect"
	"strings"
	"testing"
)

// fakeUpstreams serves every upstream API the tool reads.
func fakeUpstreams(t *testing.T) (endpoints, *[]string) {
	t.Helper()
	var auth []string
	mux := http.NewServeMux()
	mux.HandleFunc("/dl/", func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte(`[{"version":"go1.28rc1","stable":false},{"version":"go1.27.6","stable":true},{"version":"go1.26.13","stable":true}]`))
	})
	mux.HandleFunc("/releases", func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte(`{"YTD":[{"date":"2026-12-08","majorVersion":"2026.3","build":"21549",
			"notesLink":"https://youtrack.example/notes","downloads":{"imagelinux":{"link":"jetbrains/youtrack:2026.3.21549"}}}]}`))
	})
	mux.HandleFunc("/proxy/github.com/spf13/cobra/v2/@latest", func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte(`{"Version":"v2.0.1"}`))
	})
	mux.HandleFunc("/proxy/github.com/!burnt!sushi/toml/v2/@latest", func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte(`{"Version":"v2.1.0"}`))
	})
	mux.HandleFunc("/proxy/github.com/broken/mod/v2/@latest", func(w http.ResponseWriter, _ *http.Request) {
		http.Error(w, "boom", http.StatusInternalServerError)
	})
	mux.HandleFunc("/proxy/", func(w http.ResponseWriter, _ *http.Request) {
		http.Error(w, "not found: module unknown", http.StatusGone)
	})
	mux.HandleFunc("/repos/goreleaser/goreleaser/releases", func(w http.ResponseWriter, r *http.Request) {
		auth = append(auth, r.Header.Get("Authorization"))
		_, _ = w.Write([]byte(`[{"tag_name":"v2.21.0-rc1","prerelease":true},{"tag_name":"v2.20.7","html_url":"https://gh.example/v2.20.7","body":"notes"},{"tag_name":"v2.20.6","draft":true}]`))
	})
	srv := httptest.NewServer(mux)
	t.Cleanup(srv.Close)
	return endpoints{
		GoDL: srv.URL + "/dl/?mode=json", JetBrains: srv.URL + "/releases", Proxy: srv.URL + "/proxy",
		GitHub: srv.URL, OpenAPI: srv.URL + "/openapi.json", GitHubToken: "tok", Client: srv.Client(),
	}, &auth
}

func TestSourcesReadTheUpstreamAPIs(t *testing.T) {
	e, auth := fakeUpstreams(t)
	ctx := context.Background()

	gos, err := e.goReleases(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if want := []release{{Version: "1.27.6", URL: "https://go.dev/doc/devel/release#go1.27.6"}, {Version: "1.26.13", URL: "https://go.dev/doc/devel/release#go1.26.13"}}; !reflect.DeepEqual(gos, want) {
		t.Errorf("goReleases = %+v, want only the stable ones %+v", gos, want)
	}

	yt, err := e.youtrackRelease(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if want := (release{Version: "2026.3", Build: "21549", Date: "2026-12-08", URL: "https://youtrack.example/notes", Image: "jetbrains/youtrack:2026.3.21549"}); yt != want {
		t.Errorf("youtrackRelease = %+v, want %+v", yt, want)
	}

	rels, err := e.githubReleases(ctx, "goreleaser/goreleaser")
	if err != nil {
		t.Fatal(err)
	}
	if len(rels) != 1 || rels[0].Version != "v2.20.7" || rels[0].Notes != "notes" {
		t.Errorf("githubReleases = %+v, want only the published v2.20.7", rels)
	}
	if len(*auth) != 1 || (*auth)[0] != "Bearer tok" {
		t.Errorf("GitHub requests carried %q, want the token", *auth)
	}
}

func TestModuleMajorFindsTheNextModulePath(t *testing.T) {
	e, _ := fakeUpstreams(t)
	ctx := context.Background()
	for _, tc := range []struct {
		path, ver, next, latest string
		found, fails            bool
	}{
		{"github.com/spf13/cobra", "v1.10.2", "github.com/spf13/cobra/v2", "v2.0.1", true, false},
		{"github.com/BurntSushi/toml", "v1.4.0", "github.com/BurntSushi/toml/v2", "v2.1.0", true, false}, // escaped for the proxy
		{"github.com/cli/go-gh/v2", "v2.17.1", "github.com/cli/go-gh/v3", "", false, false},              // 410: no v3
		{"golang.org/x/net", "v0.64.0", "", "", false, false},                                            // v0: Dependabot's job
		{"github.com/broken/mod", "v1.0.0", "github.com/broken/mod/v2", "", false, true},
	} {
		rel, next, found, err := e.moduleMajor(ctx, tc.path, tc.ver)
		if (err != nil) != tc.fails || found != tc.found || next != tc.next || rel.Version != tc.latest {
			t.Errorf("moduleMajor(%s) = %+v, %q, %v, %v", tc.path, rel, next, found, err)
		}
	}
}

func TestGetReportsHTTPErrors(t *testing.T) {
	e, _ := fakeUpstreams(t)
	_, err := e.get(context.Background(), e.Proxy+"/github.com/broken/mod/v2/@latest", false)
	if err == nil || !strings.Contains(err.Error(), "500") || !strings.Contains(err.Error(), "boom") {
		t.Errorf("get = %v, want the status and body", err)
	}
}
