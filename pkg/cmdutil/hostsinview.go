package cmdutil

import (
	"slices"

	"github.com/BrainerVirus/youtrack-cli/internal/config"
)

// HostsInView returns the logged-in host keys a command run in the working
// directory may probe or name, and how many others it must not: a host
// whose `auth paths` tie it to other folders is left out unless the folder
// rule picks it here or it is the host this folder uses (see suggestable).
func (f *Factory) HostsInView(cfg *config.Config) (shown []string, hidden int) {
	all := cfg.HostKeys()
	shown = f.suggestable(cfg, all)
	if h, _, err := f.HostResolution(cfg); err == nil && cfg.Host(h.Key) != nil && !slices.Contains(shown, h.Key) {
		shown = append(shown, h.Key)
		slices.Sort(shown)
	}
	return shown, len(all) - len(shown)
}
