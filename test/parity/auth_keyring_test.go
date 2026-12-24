//go:build linux

package parity

import (
	"os"
	"os/exec"
	"strings"
	"testing"

	"github.com/zalando/go-keyring"
)

const collections = "/org/freedesktop/secrets/collection/"

// askKeyring calls a method of the Secret Service on a private bus.
func askKeyring(t *testing.T, bus, method string, args ...string) {
	t.Helper()
	cmd := exec.CommandContext(t.Context(), "dbus-send", append([]string{
		"--bus=" + bus, "--print-reply", "--dest=org.freedesktop.secrets",
		"/org/freedesktop/secrets", "org.freedesktop.Secret.Service." + method,
	}, args...)...)
	cmd.Env = []string{"PATH=" + os.Getenv("PATH"), "DBUS_SESSION_BUS_ADDRESS=" + bus}
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("%s: %v\n%s", method, err, out)
	}
}

// storeKey names the entry that TestStoreEmptyToken writes.
const storeKey = "PARITY_STORE_EMPTY_TOKEN"

// TestStoreEmptyToken is not a test: storeEmptyToken runs it in a process of
// its own, whose only bus is a private one.
func TestStoreEmptyToken(t *testing.T) {
	key := os.Getenv(storeKey)
	if key == "" {
		t.Skip("run by TestAuthKeyringChoices")
	}
	if err := keyring.Set("ytrack:"+key, "token", ""); err != nil {
		t.Fatal(err)
	}
}

func storeEmptyToken(t *testing.T, bus, key string) {
	t.Helper()
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	cmd := exec.CommandContext(t.Context(), exe, "-test.run=^TestStoreEmptyToken$") //nolint:gosec // this test binary
	home := t.TempDir()
	cmd.Env = []string{storeKey + "=" + key, "DBUS_SESSION_BUS_ADDRESS=" + bus, "HOME=" + home, "XDG_RUNTIME_DIR=" + home}
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("%v\n%s", err, out)
	}
}

// TestAuthKeyringChoices checks which collection of the keyring holds the
// token, and what a locked keyring and an empty token lead to.
func TestAuthKeyringChoices(t *testing.T) {
	goBin, ports := binaries(t)
	token := ytrack("auth", "token", "--host", "{A}")
	for name, bin := range ports {
		for _, c := range []struct {
			name  string
			login bool
		}{
			{"the login collection, though another is the default", true},
			{"the default collection without a login one", false},
		} {
			t.Run(name+"/"+c.name, func(t *testing.T) {
				bus := startKeyring(t, c.login)
				askKeyring(t, bus, "SetAlias", "string:default", "objpath:"+collections+"session")
				for _, dir := range [][2]string{{goBin, bin}, {bin, goBin}} {
					a, b := twoServers(t)
					e := newAuthEnv(t, a, b, bus)
					if o := e.run(t, dir[0], login("http://{A}")); o.code != 0 {
						t.Fatalf("%s: exit %d\n%s", dir[0], o.code, o.stderr)
					}
					if o := e.run(t, dir[1], token); o.stdout != a.Token+"\n" {
						t.Errorf("%s does not find the token of %s: exit %d\n%s", dir[1], dir[0], o.code, o.stderr)
					}
				}
			})
		}
		t.Run(name+"/a keyring that stays locked", func(t *testing.T) {
			bus := startKeyring(t, true)
			a, b := twoServers(t)
			e := newAuthEnv(t, a, b, bus)
			if o := e.run(t, goBin, login("http://{A}")); o.code != 0 {
				t.Fatalf("exit %d\n%s", o.code, o.stderr)
			}
			// Nothing on this bus can ask for the password.
			askKeyring(t, bus, "Lock", "array:objpath:"+collections+"login")
			for _, s := range []step{token, login("http://{A}")} {
				want := e.run(t, goBin, s)
				if want.code == 0 || !strings.Contains(want.stderr, "failed to unlock") {
					t.Fatalf("Go: exit %d\n%s", want.code, want.stderr)
				}
				compare(t, e.run(t, bin, s), want)
			}
		})
		t.Run(name+"/an empty token", func(t *testing.T) {
			bus := startKeyring(t, true)
			a, b := twoServers(t)
			e := newAuthEnv(t, a, b, bus)
			// First: storing in the file removes the one in the keyring.
			if o := e.run(t, goBin, login("http://{A}", "--insecure-storage")); o.code != 0 {
				t.Fatalf("exit %d\n%s", o.code, o.stderr)
			}
			storeEmptyToken(t, bus, a.Key())
			for _, s := range []step{token, ytrack("auth", "status")} {
				want := e.run(t, goBin, s)
				if want.code != 0 {
					t.Fatalf("Go: exit %d\n%s", want.code, want.stderr)
				}
				compare(t, e.run(t, bin, s), want)
			}
		})
	}
}
