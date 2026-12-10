//go:build verifierblob

package upgrade

import _ "embed" // the ytrack-verify helper

// verifierBlob is cmd/ytrack-verify for this platform, gzip-compressed
// (`make verifier-blobs`). Unused until an upgrade, so its pages are never
// read on other commands.
//
//go:embed verifierblob/ytrack-verify_windows_arm64.gz
var verifierBlob string
