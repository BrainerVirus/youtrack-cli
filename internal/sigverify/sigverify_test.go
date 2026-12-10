package sigverify_test

import (
	"encoding/json"
	"regexp"
	"testing"

	"github.com/BrainerVirus/youtrack-cli/internal/sigverify"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade/upgradetest"
)

var checksums = []byte("0123  ytrack_1.0.0_linux_amd64.tar.gz\n")

func TestVerifyBundle(t *testing.T) {
	s := upgradetest.NewSigstore(t)
	trust := s.Trust()

	for name, sign := range map[string]func([]byte, string, string) []byte{
		"a Rekor entry and a signed timestamp":      s.Sign,
		"a Rekor entry only (cosign with Rekor v1)": s.SignTlogOnly,
	} {
		t.Run("given a release workflow signature with "+name+", it verifies", func(t *testing.T) {
			if err := sigverify.VerifyBundle(sign(checksums, upgradetest.ReleaseSubject, upgradetest.GitHubIssuer), checksums, trust); err != nil {
				t.Fatal(err)
			}
		})
	}

	t.Run("given a release workflow signature for refs/tags/v1.2.3, it verifies", func(t *testing.T) {
		subject := "https://github.com/BrainerVirus/youtrack-cli/.github/workflows/release.yml@refs/tags/v1.2.3"
		if err := sigverify.VerifyBundle(s.Sign(checksums, subject, upgradetest.GitHubIssuer), checksums, trust); err != nil {
			t.Fatal(err)
		}
	})

	good := func() []byte { return s.Sign(checksums, upgradetest.ReleaseSubject, upgradetest.GitHubIssuer) }
	refused := map[string]struct {
		bundle   func() []byte
		artifact []byte
		trust    *sigverify.Trust
	}{
		"another repository's workflow": {
			bundle: func() []byte {
				return s.Sign(checksums, "https://github.com/evil/youtrack-cli/.github/workflows/release.yml@refs/tags/v1.0.0", upgradetest.GitHubIssuer)
			},
		},
		"another workflow of this repository": {
			bundle: func() []byte {
				return s.Sign(checksums, "https://github.com/BrainerVirus/youtrack-cli/.github/workflows/ci.yml@refs/heads/main", upgradetest.GitHubIssuer)
			},
		},
		"a run dispatched from main": {
			bundle: func() []byte {
				return s.Sign(checksums, "https://github.com/BrainerVirus/youtrack-cli/.github/workflows/release.yml@refs/heads/main", upgradetest.GitHubIssuer)
			},
		},
		"a feature branch": {
			bundle: func() []byte {
				return s.Sign(checksums, "https://github.com/BrainerVirus/youtrack-cli/.github/workflows/release.yml@refs/heads/evil", upgradetest.GitHubIssuer)
			},
		},
		"another OIDC issuer": {
			bundle: func() []byte { return s.Sign(checksums, upgradetest.ReleaseSubject, "https://accounts.example.com") },
		},
		"a changed file": {bundle: good, artifact: append([]byte("x"), checksums...)},
		"an untrusted Sigstore": {bundle: func() []byte {
			return upgradetest.NewSigstore(t).Sign(checksums, upgradetest.ReleaseSubject, upgradetest.GitHubIssuer)
		}},
		"the SCT check on, for certificates without SCTs": {
			bundle: good,
			trust:  &sigverify.Trust{Material: trust.Material, Identity: sigverify.ReleaseIdentity},
		},
		"a tampered log entry": {
			bundle: func() []byte {
				return editBundle(t, good(), func(b map[string]any) {
					e := b["verificationMaterial"].(map[string]any)["tlogEntries"].([]any)[0].(map[string]any)
					e["logIndex"] = "1"
				})
			},
		},
		"no log entry": {
			bundle: func() []byte {
				return editBundle(t, good(), func(b map[string]any) {
					delete(b["verificationMaterial"].(map[string]any), "tlogEntries")
				})
			},
		},
		"a swapped signature": {
			bundle: func() []byte {
				var o map[string]any
				_ = json.Unmarshal(s.Sign([]byte("other"), upgradetest.ReleaseSubject, upgradetest.GitHubIssuer), &o)
				return editBundle(t, good(), func(b map[string]any) {
					b["messageSignature"].(map[string]any)["signature"] = o["messageSignature"].(map[string]any)["signature"]
				})
			},
		},
		"garbage": {bundle: func() []byte { return []byte("not json") }},
	}
	for name, tc := range refused {
		t.Run("given "+name+", it refuses", func(t *testing.T) {
			artifact := tc.artifact
			if artifact == nil {
				artifact = checksums
			}
			tr := trust
			if tc.trust != nil {
				tr = *tc.trust
			}
			err := sigverify.VerifyBundle(tc.bundle(), artifact, tr)
			if err == nil {
				t.Fatal("verified, want an error")
			}
			t.Log(err)
		})
	}
}

func editBundle(t *testing.T, b []byte, edit func(map[string]any)) []byte {
	t.Helper()
	var m map[string]any
	if err := json.Unmarshal(b, &m); err != nil {
		t.Fatal(err)
	}
	edit(m)
	out, err := json.Marshal(m)
	if err != nil {
		t.Fatal(err)
	}
	return out
}

func TestReleaseIdentityAcceptsOnlyReleaseRefs(t *testing.T) {
	const wf = "https://github.com/BrainerVirus/youtrack-cli/.github/workflows/release.yml@"
	for ref, want := range map[string]bool{
		"refs/tags/v1.2.3":       true,
		"refs/tags/v1.2.3-rc.1":  true,
		"refs/heads/main":        false,
		"refs/tags/latest":       false,
		"refs/heads/main-evil":   false,
		"refs/pull/1/merge":      false,
		"refs/tags/v1.2.3\nmore": false,
	} {
		if got := regexp.MustCompile(sigverify.ReleaseIdentity.SubjectRegexp).MatchString(wf + ref); got != want {
			t.Errorf("%s: match = %v, want %v", ref, got, want)
		}
	}
}
