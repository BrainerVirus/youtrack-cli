package update_test

import (
	"context"
	"net/http"
	"testing"

	"github.com/BrainerVirus/youtrack-cli/internal/update"
)

// TestAuthorizeOnlyTheAPIHost covers the one guard between a token and a URL
// read from a release response (an asset's "url" field): only an https request
// to the API root's host and port gets the header.
func TestAuthorizeOnlyTheAPIHost(t *testing.T) {
	const api = "https://api.example.test"
	token := func(context.Context) string { return "tok-invented" }
	cases := []struct {
		name, url, api string
		token          func(context.Context) string
		want           bool
	}{
		{"api host", "https://api.example.test/repos/x/releases/assets/1", api, token, true},
		{"api host, other case", "https://API.example.test/repos/x", api, token, true},
		{"another host", "https://objects.example.test/repos/x/releases/assets/1", api, token, false},
		{"api host, other port", "https://api.example.test:8443/repos/x", api, token, false},
		{"plain http", "http://api.example.test/repos/x", api, token, false},
		{"suffix lookalike", "https://api.example.test.evil.test/repos/x", api, token, false},
		{"api root not https", "http://api.example.test/repos/x", "http://api.example.test", token, false},
		{"no token source", "https://api.example.test/repos/x", api, nil, false},
		{"empty token", "https://api.example.test/repos/x", api, func(context.Context) string { return "" }, false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			req, err := http.NewRequest(http.MethodGet, tc.url, nil)
			if err != nil {
				t.Fatal(err)
			}
			update.Authorize(context.Background(), req, tc.token, tc.api)
			got := req.Header.Get("Authorization")
			if tc.want && got != "Bearer tok-invented" {
				t.Fatalf("Authorization = %q, want the bearer token", got)
			}
			if !tc.want && got != "" {
				t.Fatalf("Authorization = %q, want none", got)
			}
		})
	}
}
