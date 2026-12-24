package main

import (
	"os"
	"os/exec"
	"strings"
	"testing"
)

const keepSigstoreOut = "keep sigstore-go behind cmd/ytrack-verify"

// heavyDeps are module prefixes ytrack must not link, with where they belong.
// sigstore-go pulled about 200 packages into every ytrack run, whose init
// functions alone cost several ms and ~10 MB of RSS: only cmd/ytrack-verify,
// which ytrack embeds and runs during an upgrade, may link them
// (docs/design/upgrade-verifier.md). sprig (and through it semver, decimal,
// goutils and cast) came with go-gh's template package; its init ran on every
// command for five --template functions internal/output/ghtemplate defines.
var heavyDeps = map[string]string{
	"github.com/sigstore/":                 keepSigstoreOut,
	"github.com/theupdateframework/":       keepSigstoreOut,
	"github.com/go-openapi/":               keepSigstoreOut,
	"github.com/asaskevich/govalidator":    keepSigstoreOut,
	"google.golang.org/grpc":               keepSigstoreOut,
	"google.golang.org/protobuf":           keepSigstoreOut,
	"github.com/Masterminds/":              "use internal/output/ghtemplate, not go-gh's pkg/template",
	"github.com/cli/go-gh/v2/pkg/template": "use internal/output/ghtemplate, not go-gh's pkg/template",
}

func TestYtrackDoesNotLinkSigstore(t *testing.T) {
	if testing.Short() {
		t.Skip("runs go list")
	}
	for _, platform := range []string{"linux/amd64", "darwin/arm64", "windows/amd64"} {
		for _, tags := range []string{"", "verifierblob"} {
			t.Run(platform+" tags="+tags, func(t *testing.T) {
				goos, goarch, _ := strings.Cut(platform, "/")
				// -e: without the Go releases up to 0.10 built it the release tag's embed
				// files are missing, which changes no import.
				cmd := exec.Command("go", "list", "-e", "-deps", "-tags", tags, ".")
				cmd.Env = append(os.Environ(), "GOOS="+goos, "GOARCH="+goarch, "CGO_ENABLED=0")
				out, err := cmd.Output()
				if err != nil {
					t.Fatalf("go list: %v", err)
				}
				pkgs := strings.Fields(string(out))
				if len(pkgs) < 50 {
					t.Fatalf("go list returned %d packages, want the full graph", len(pkgs))
				}
				for _, p := range pkgs {
					for h, fix := range heavyDeps {
						if strings.HasPrefix(p, h) {
							t.Errorf("cmd/ytrack-go links %s; %s", p, fix)
						}
					}
				}
			})
		}
	}

	t.Run("the helper does link sigstore-go (the check above can fail)", func(t *testing.T) {
		out, err := exec.Command("go", "list", "-deps", "../ytrack-verify").Output()
		if err != nil {
			t.Fatalf("go list: %v", err)
		}
		if !strings.Contains(string(out), "github.com/sigstore/sigstore-go/pkg/verify") {
			t.Error("cmd/ytrack-verify does not link sigstore-go/pkg/verify")
		}
	})
}
