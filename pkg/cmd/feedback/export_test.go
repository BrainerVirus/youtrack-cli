package feedback

// SetMachine makes the machine and OS user names host and user until the
// returned func restores them.
func SetMachine(host, user string) (restore func()) {
	oldHost, oldUser := hostname, username
	hostname = func() (string, error) { return host, nil }
	username = func() string { return user }
	return func() { hostname, username = oldHost, oldUser }
}
