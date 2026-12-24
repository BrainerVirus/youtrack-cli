// Command verifytest stands in for ytrack-verify in the upgrade suite: the
// same check with the same release identity, but against the suite's own
// Sigstore, whose trusted root is the file $YTRACK_TEST_TRUSTED_ROOT names.
// Its certificates carry no SCT, so that check is off.
package main

import (
	"flag"
	"fmt"
	"os"

	"github.com/sigstore/sigstore-go/pkg/root"

	"github.com/BrainerVirus/youtrack-cli/internal/sigverify"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade"
)

func main() {
	bundle := flag.String("bundle", "", "Sigstore bundle `file`")
	artifact := flag.String("artifact", "", "signed `file`")
	flag.Parse()
	if err := verify(*bundle, *artifact); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func verify(bundlePath, artifactPath string) error {
	bundle, err := os.ReadFile(bundlePath)
	if err != nil {
		return err
	}
	artifact, err := os.ReadFile(artifactPath)
	if err != nil {
		return err
	}
	material, err := root.NewTrustedRootFromPath(os.Getenv("YTRACK_TEST_TRUSTED_ROOT"))
	if err != nil {
		return err
	}
	trust := sigverify.Trust{Material: material, Identity: sigverify.ReleaseIdentity, NoSCT: true}
	if err := sigverify.VerifyBundle(bundle, artifact, trust); err != nil {
		return err
	}
	fmt.Print(upgrade.VerifiedLine(artifact))
	return nil
}
