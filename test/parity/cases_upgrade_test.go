package parity

// upgradeCases are the parity cases of `ytrack upgrade`. They must fail before
// any request: these binaries would ask the real GitHub. What an upgrade does
// is compared in test/upgrade, against a fake one.
var upgradeCases = [][]string{
	{"upgrade", "--help"},
	{"upgrade", "now"},
	{"upgrade", "now", "--auto", "--check"},
	{"upgrade", "--version"},
	{"upgrade", "--check=maybe"},
	{"upgrade", "--chek"},
	{"upgrade", "--auto", "--check"},
	{"upgrade", "--auto", "--version", "v0.10.1"},
	{"upgrade", "--refresh", "--auto"},
	{"upgrade", "--refresh", "--version", "v0.10.1", "--check"},
}
