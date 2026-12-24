// Command ytrack-verify checks that a Sigstore bundle is a keyless signature
// of a file by ytrack's release workflow (sigverify.ReleaseIdentity), against
// Sigstore's public-good trusted root fetched through TUF.
//
// It is not shipped. The Go releases up to 0.10 embedded it and ran it during
// `ytrack upgrade`; it stays with the Go reference that the upgrade tests build
// (docs/design/upgrade-verifier.md). On success it prints
// upgrade.VerifiedLine and exits 0; on any failure it prints the reason to
// stderr and exits 1.
package main

import (
	"errors"
	"flag"
	"fmt"
	"io"
	"os"

	"github.com/sigstore/sigstore-go/pkg/root"

	"github.com/BrainerVirus/youtrack-cli/internal/sigverify"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade"
)

func main() { os.Exit(run(os.Args[1:], os.Stdout, os.Stderr)) }

func run(args []string, stdout, stderr io.Writer) int {
	fs := flag.NewFlagSet(upgrade.HelperName, flag.ContinueOnError)
	fs.SetOutput(stderr)
	bundlePath := fs.String("bundle", "", "Sigstore bundle `file` (cosign sign-blob --bundle)")
	artifactPath := fs.String("artifact", "", "signed `file`")
	// Tests only: verify offline against a trusted root snapshot. ytrack
	// never passes it; the signer identity cannot be changed at all.
	rootPath := fs.String("trusted-root", "", "trusted_root.json `file` instead of Sigstore's TUF repository (tests)")
	if err := fs.Parse(args); err != nil {
		return 1
	}
	if err := verify(*bundlePath, *artifactPath, *rootPath, stdout); err != nil {
		_, _ = fmt.Fprintln(stderr, err)
		return 1
	}
	return 0
}

func verify(bundlePath, artifactPath, rootPath string, stdout io.Writer) error {
	if bundlePath == "" || artifactPath == "" {
		return errors.New("usage: ytrack-verify --bundle FILE --artifact FILE")
	}
	bundle, err := os.ReadFile(bundlePath)
	if err != nil {
		return err
	}
	artifact, err := os.ReadFile(artifactPath)
	if err != nil {
		return err
	}
	var material root.TrustedMaterial
	if rootPath != "" {
		if material, err = root.NewTrustedRootFromPath(rootPath); err != nil {
			return fmt.Errorf("%w: %w", sigverify.ErrSignature, err)
		}
	} else if material, err = sigverify.PublicGoodTrustedRoot(); err != nil {
		return err
	}
	trust := sigverify.Trust{Material: material, Identity: sigverify.ReleaseIdentity}
	if err := sigverify.VerifyBundle(bundle, artifact, trust); err != nil {
		return err
	}
	_, err = io.WriteString(stdout, upgrade.VerifiedLine(artifact))
	return err
}
