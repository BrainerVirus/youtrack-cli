//go:build verifierblob

package upgrade

import _ "embed" // the ytrack-verify helper

// verifierBlob is cmd/ytrack-verify for this platform, gzip-compressed
// (the Go releases up to 0.10 built it). Unused until an upgrade, so its pages are never
// read on other commands.
//
//go:embed verifierblob/ytrack-verify_windows_amd64.gz
var verifierBlob string
