//go:build unix

package root_test

import (
	"net/http"
	"strings"
	"syscall"
	"testing"

	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/root"
)

func TestInterrupt(t *testing.T) {
	t.Run("given SIGINT while a request is in flight, Execute stops it and exits 2", func(t *testing.T) {
		started := make(chan struct{}, 1)
		env, _ := server(t, func(_ int32, _ http.ResponseWriter, r *http.Request) {
			started <- struct{}{}
			<-r.Context().Done()
		})
		go func() {
			<-started
			_ = syscall.Kill(syscall.Getpid(), syscall.SIGINT)
		}()
		if code := root.Execute(env.Factory, []string{"api", "/users/me"}); code != 2 {
			t.Fatalf("exit %d, want 2: %s", code, env.Stderr)
		}
		if got := strings.TrimSpace(env.Stderr.String()); got != "cancelled" {
			t.Errorf("stderr = %q, want cancelled", got)
		}
	})
}
