package parity

// doctorCases are the parity cases of `ytrack doctor` that name neither the
// binary's place nor its version: the builds of TestParity differ in both. The
// rest are in doctor_run_test.go.
var doctorCases = [][]string{
	{"doctor", "--help"},
	{"doctor", "extra"},
	{"doctor", "extra", "--yes"},
	{"doctor", "--yes"},
	{"doctor", "--yes", "--json"},
	{"doctor", "--yes", "--fix=false"},
	{"doctor", "--json=maybe"},
	{"doctor", "--all-host"},
	{"doctor", "--offline"},
}
