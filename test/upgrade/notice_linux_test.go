package upgrade

import (
	"fmt"
	"io"
	"os"
	"strings"
	"syscall"
	"testing"
	"time"
	"unsafe"

	"github.com/BrainerVirus/youtrack-cli/internal/update"
)

// onTerminal runs ytrack with stderr on a terminal of its own and returns what
// it printed there.
func (w *world) onTerminal(args ...string) string {
	w.t.Helper()
	master, err := os.OpenFile("/dev/ptmx", os.O_RDWR|syscall.O_NOCTTY, 0)
	if err != nil {
		w.t.Skipf("no terminals here: %v", err)
	}
	defer func() { _ = master.Close() }()
	var unlock, n int32
	for req, p := range map[uintptr]*int32{syscall.TIOCSPTLCK: &unlock, syscall.TIOCGPTN: &n} {
		if _, _, e := syscall.Syscall(syscall.SYS_IOCTL, master.Fd(), req, uintptr(unsafe.Pointer(p))); e != 0 {
			w.t.Fatal(e)
		}
	}
	tty, err := os.OpenFile(fmt.Sprintf("/dev/pts/%d", n), os.O_RDWR|syscall.O_NOCTTY, 0)
	if err != nil {
		w.t.Fatal(err)
	}
	cmd := w.command(args...)
	cmd.Stderr = tty
	if err := cmd.Start(); err != nil {
		w.t.Fatal(err)
	}
	_ = tty.Close()
	said := make(chan string)
	go func() {
		b, _ := io.ReadAll(master) // ends with an error once ytrack is gone
		said <- string(b)
	}()
	_ = cmd.Wait()
	return w.clean(strings.ReplaceAll(<-said, "\r\n", "\n"))
}

func TestNoticesOnATerminal(t *testing.T) {
	b := built(t)
	known := update.State{
		CheckedAt: ago(time.Minute), LatestVersion: newVersion, LatestURL: "https://example.com/v0.11.0",
		Auto: update.AutoState{From: "0.9.0", To: oldVersion, UpgradedAt: ago(time.Hour)},
	}
	failed := known
	failed.Auto = update.AutoState{FailedVersion: newVersion, FailedAt: ago(time.Hour), Error: "HTTP \x1b[31m502 é", Failures: 1, RetryAt: ago(-time.Hour)}
	told := known
	told.NotifiedAt, told.NotifiedVersion, told.Auto.Announced = ago(time.Hour), newVersion, true
	const notice = "A new release of ytrack is available: 0.10.1 → 0.11.0; run `ytrack upgrade` (https://example.com/v0.11.0)\n"
	for _, c := range []struct {
		name   string
		state  update.State
		exe    string
		args   []string
		config string
		says   string
		never  string
	}{
		{name: "a newer release and a finished upgrade", state: known, says: notice + "ytrack upgraded 0.9.0 → 0.10.1 in the background\n"},
		{name: "a failed upgrade", state: failed, says: "The background upgrade to 0.11.0 failed at "},
		{name: "a release already announced", state: told, never: "ytrack upgraded"},
		{name: "JSON output", state: known, args: []string{"issue", "list", "--json", "id"}, says: "ytrack: ", never: "available"},
		{name: "check_update: false", state: known, config: "check_update: false\n", never: "available"},
		{name: "auto_upgrade: false", state: known, config: "auto_upgrade: false\n", says: notice},
		{name: "a command that fails", state: known, args: []string{"issue", "list"}, says: notice},
		{name: "too many arguments", state: known, args: []string{"version", "extra"}, says: "unexpected argument", never: "available"},
		{name: "a command that never checks", state: known, args: []string{"completion", "bash"}, never: "available"},
		{name: "Homebrew", state: known, exe: "Caskroom/ytrack/0.10.1/ytrack", says: "run `brew upgrade brainervirus/tap/ytrack`"},
	} {
		t.Run("given "+c.name+", both builds say the same", func(t *testing.T) {
			run := func(bin string) (string, string, update.State) {
				exe, args := c.exe, c.args
				if exe == "" {
					exe = "bin/ytrack"
				}
				if args == nil {
					args = []string{"version"}
				}
				w := install(t, bin, exe, newGitHub(t))
				w.writeState(c.state)
				if c.config != "" {
					w.config(c.config)
				}
				before := time.Now()
				first := w.onTerminal(args...)
				state := w.stateSince(before)
				return first, w.onTerminal(args...), state
			}
			want, wantAgain, wantState := run(b.goOld)
			got, again, state := run(b.rustOld)
			if !strings.Contains(want, c.says) || c.never != "" && strings.Contains(want, c.never) {
				t.Fatalf("the Go build does not do what this is about: %q", want)
			}
			if got != want || again != wantAgain {
				t.Errorf("got  %q then %q\nwant %q then %q", got, again, want, wantAgain)
			}
			if state != wantState {
				t.Errorf("state.yml: got\n%+v\nwant\n%+v", state, wantState)
			}
		})
	}
}
