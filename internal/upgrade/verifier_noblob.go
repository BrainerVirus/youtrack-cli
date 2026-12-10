//go:build !verifierblob || !((linux || darwin || windows) && (amd64 || arm64))

package upgrade

// verifierBlob is empty without the verifierblob build tag: this build cannot
// verify releases, so it does not install them (see HasVerifier).
var verifierBlob string
