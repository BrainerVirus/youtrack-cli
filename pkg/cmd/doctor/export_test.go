package doctor

// SetExecutable makes the doctor see path as the running binary until the
// returned func restores it.
func SetExecutable(path string) (restore func()) {
	old := executable
	executable = func() (string, error) { return path, nil }
	return func() { executable = old }
}
