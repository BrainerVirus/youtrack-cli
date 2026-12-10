package main

import (
	"os"
	"os/exec"
	"strings"
	"testing"
)

// heavyDeps are the module prefixes that sigstore-go pulled into every ytrack
// run: about 200 packages whose init functions alone cost several ms and
// ~10 MB of RSS. Only cmd/ytrack-verify, which ytrack embeds and runs during
// an upgrade, may link them (docs/design/upgrade-verifier.md).
var heavyDeps = []string{
	"github.com/sigstore/",
	"github.com/theupdateframework/",
	"github.com/go-openapi/",
	"github.com/asaskevich/govalidator",
	"google.golang.org/grpc",
	"google.golang.org/protobuf",
}

func TestYtrackDoesNotLinkSigstore(t *testing.T) {
	if testing.Short() {
		t.Skip("runs go list")
	}
	for _, platform := range []string{"linux/amd64", "darwin/arm64", "windows/amd64"} {
		for _, tags := range []string{"", "verifierblob"} {
			t.Run(platform+" tags="+tags, func(t *testing.T) {
				goos, goarch, _ := strings.Cut(platform, "/")
				// -e: without `make verifier-blobs` the release tag's embed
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
					for _, h := range heavyDeps {
						if strings.HasPrefix(p, h) {
							t.Errorf("cmd/ytrack links %s; keep sigstore-go behind cmd/ytrack-verify", p)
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
