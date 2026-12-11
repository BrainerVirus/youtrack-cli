package doctor

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"os"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/auth"
	"github.com/BrainerVirus/youtrack-cli/internal/config"
	"github.com/BrainerVirus/youtrack-cli/internal/hosts"
	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/adapter"
	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/transport"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmdutil"
)

// defaultTimeout bounds each of the doctor's requests unless YTRACK_TIMEOUT
// says otherwise.
const defaultTimeout = 5 * time.Second

// maxSkew is the clock difference to a host worth a warning.
const maxSkew = 2 * time.Minute

// requestTimeout is the limit of each request (each attempt of a retried
// one): $YTRACK_TIMEOUT, warning about an invalid value, else
// defaultTimeout.
func requestTimeout(f *cmdutil.Factory) time.Duration {
	if d := f.RequestTimeout(); d > 0 {
		return d
	}
	return defaultTimeout
}

// target is a host the doctor checks.
type target struct {
	host  hosts.Host
	entry *config.HostEntry // nil for a host only the environment names
}

// hostChecks checks the logged-in hosts, the default host, the host this
// folder uses and the keyring, then each host in view: its token, and
// concurrently whether it answers, accepts the token, its version, UI
// language and clock. A host fenced to other folders is neither probed nor
// named unless allHosts or --host names it.
func hostChecks(ctx context.Context, f *cmdutil.Factory, cfg *config.Config, allHosts bool, r *Report) {
	active, res, activeErr := f.HostResolution(cfg)
	shown, hidden := f.HostsInView(cfg)
	if allHosts {
		shown, hidden = cfg.HostKeys(), 0
	}
	envToken := os.Getenv("YTRACK_TOKEN") != ""
	envHost := activeErr == nil && envToken && cfg.Host(active.Key) == nil

	// Logged-in hosts.
	c := Check{ID: "hosts.configured", Status: Pass}
	switch {
	case len(cfg.HostKeys()) == 0 && envHost:
		c.Summary = "no host logged in; using " + active.Key + " with YTRACK_TOKEN"
	case len(cfg.HostKeys()) == 0:
		c.Status, c.Summary, c.Fix = Fail, "no YouTrack host is logged in", "ytrack auth login"
	default:
		c.Summary = fmt.Sprintf("%d logged-in host(s): %s", len(shown), strings.Join(shown, ", "))
		if len(shown) == 0 {
			c.Summary = "no logged-in host is meant for this folder"
		}
		if hidden > 0 {
			c.Summary += fmt.Sprintf("; %d more tied to other folders by `auth paths`, not shown here (`ytrack doctor --all-hosts` checks them)", hidden)
		}
	}
	r.add(c)

	// The default host.
	c = Check{ID: "hosts.default", Status: Pass}
	def := cfg.DefaultHost()
	switch {
	case len(cfg.HostKeys()) == 0:
		c.Summary = "no default host (none logged in)"
	case def == "":
		c.Status, c.Summary, c.Fix = Warn, "no default host is set", "ytrack auth switch --host <host>"
	case cfg.Host(def) == nil:
		c.Status, c.Summary, c.Fix = Fail, "the default host "+def+" is not logged in", "ytrack auth switch --host <host>, or ytrack auth login --host "+def
	case !slices.Contains(shown, def):
		c.Summary = "the default host is tied to other folders (not named here)"
	default:
		c.Summary = "default host: " + def
	}
	r.add(c)

	// The host this folder uses.
	c = Check{ID: "hosts.folder", Status: Pass}
	switch {
	case activeErr != nil && len(cfg.HostKeys()) == 0:
		c.Summary = "no host for this folder (none logged in)"
	case activeErr != nil:
		c.Status, c.Summary = Fail, "cannot pick a host for this folder: "+activeErr.Error()
		c.Fix = "ytrack auth login, or fix the paths `ytrack auth paths` lists"
		if strings.Contains(activeErr.Error(), "differ only by case") {
			c.Fix = "remove one of the two paths with `ytrack auth paths --remove`"
		}
	default:
		c.Summary = "this folder uses " + active.Key + ", chosen " + res.Why()
		if res.Source == cmdutil.HostFromDefault && len(cfg.HostKeys()) > 1 {
			c.Summary += " (no `auth paths` match this folder)"
		}
	}
	r.add(c)

	// The OS keyring.
	c = Check{ID: "keyring", Status: Pass, Summary: "the OS keyring answers"}
	if err := auth.ProbeKeyring(); err != nil {
		c.Status, c.Summary = Warn, "the OS keyring does not answer: "+err.Error()
		c.Fix = "unlock or start your keyring (Secret Service on Linux: gnome-keyring or KeePassXC), or log in with `ytrack auth login --insecure-storage`"
		for _, k := range shown {
			if e := cfg.Host(k); e != nil && e.Storage != config.StorageFile {
				c.Status = Fail
			}
		}
	}
	r.add(c)

	// Each host in view, or the one --host names.
	var targets []target
	switch {
	case f.HostFlag != "":
		if activeErr == nil {
			targets = append(targets, target{host: active, entry: cfg.Host(active.Key)})
		}
	default:
		for _, k := range shown {
			e := cfg.Host(k)
			h, err := hosts.Parse(e.URL)
			if err != nil {
				h = hosts.Host{URL: e.URL, Key: k}
			}
			targets = append(targets, target{host: h, entry: e})
		}
		if envHost {
			targets = append(targets, target{host: active})
		}
	}
	timeout := requestTimeout(f)
	results := make([][]Check, len(targets))
	people := make([][]string, len(targets))
	var wg sync.WaitGroup
	for i, t := range targets {
		isActive := activeErr == nil && t.host.Key == active.Key
		token, source, err := tokenFor(f, cfg, t.host, isActive)
		tc := tokenCheck(t, token, source, err)
		wg.Add(1)
		go func() {
			defer wg.Done()
			checks, who := probe(ctx, f, t, token, timeout)
			results[i] = append([]Check{tc}, checks...)
			people[i] = who
		}()
	}
	wg.Wait()
	for i := range targets {
		for _, c := range results[i] {
			r.add(c)
		}
		r.People = append(r.People, people[i]...)
	}
}

func tokenFor(f *cmdutil.Factory, cfg *config.Config, h hosts.Host, active bool) (token, source string, err error) {
	if active {
		return f.ResolveToken(cfg, h)
	}
	return f.CredentialStore(cfg).Get(h.Key)
}

func tokenCheck(t target, token, source string, err error) Check {
	c := Check{ID: "token@" + t.host.Key, Status: Pass}
	switch {
	case err != nil:
		c.Status, c.Summary = Fail, "cannot read the token: "+err.Error()
		c.Fix = "unlock your OS keyring, or log in again with `ytrack auth login --host " + t.host.Key + "`"
	case token == "":
		c.Status, c.Summary, c.Fix = Fail, "no token stored", "ytrack auth login --host "+t.host.Key
	case source == auth.SourceEnv:
		c.Summary = "token from YTRACK_TOKEN (overrides the stored one)"
	case source == auth.SourceFile:
		c.Summary = "token from credentials.yml (plain file, saved with --insecure-storage)"
	default:
		c.Summary = "token from the OS keyring"
	}
	return c
}

// probe asks the host for its version (no token needed), the token's
// account with the server's clock, and the account's UI language. It
// returns the checks and the login and name it saw.
//
// Each request gets timeout per attempt and its own deadline, long enough
// for all its retries (transport.RetryBudget), so a slow earlier request
// never leaves a later check less than its full limit; and the deadline
// never cuts an attempt short, since the client starts no retry that would
// not fit before it.
func probe(ctx context.Context, f *cmdutil.Factory, t target, token string, timeout time.Duration) ([]Check, []string) {
	key := t.host.Key
	client := f.NewClientTimeout(t.host, token, timeout)
	call := func() (context.Context, context.CancelFunc) {
		return context.WithTimeout(ctx, transport.RetryBudget(timeout))
	}
	why := func(rctx context.Context, err error) string { return reason(rctx, err, timeout) }
	var checks []Check
	rctx, cancel := call()
	start := time.Now()
	sc, err := adapter.InstanceConfig(rctx, client)
	elapsed := time.Since(start).Round(time.Millisecond)
	cancel()
	var apiErr *transport.APIError
	if err != nil && !errors.As(err, &apiErr) {
		return []Check{{
			ID: "reachable@" + key, Status: Fail,
			Summary: "cannot reach " + t.host.URL + ": " + why(rctx, err),
			Fix:     "check the URL (`ytrack auth status`), your network, VPN or proxy (HTTPS_PROXY); raise YTRACK_TIMEOUT on a slow link",
		}}, nil
	}
	checks = append(checks, Check{ID: "reachable@" + key, Status: Pass, Summary: fmt.Sprintf("%s answers (%s)", t.host.URL, elapsed)})

	version := Check{ID: "version@" + key, Status: Pass}
	edition := "YouTrack Server"
	if cloud(t.host) {
		edition = "YouTrack Cloud"
	}
	switch {
	case err != nil:
		version.Summary = edition + ", version not reported (" + apiErr.Status + ")"
	case sc.Version == "":
		version.Summary = edition + ", version not reported"
	default:
		version.Summary = edition + " " + sc.Version
		if sc.Build != "" {
			version.Summary += " (build " + sc.Build + ")"
		}
	}
	checks = append(checks, version)
	if token == "" {
		return checks, nil
	}

	rctx, cancel = call()
	user, date, err := adapter.CurrentUserAt(rctx, client)
	cancel()
	now := f.Clock()
	authc := Check{ID: "auth@" + key, Status: Pass}
	switch {
	case errors.As(err, &apiErr) && apiErr.StatusCode == http.StatusUnauthorized:
		authc.Status, authc.Summary = Fail, "the token is rejected (HTTP 401)"
		authc.Fix = "create a new token and run `ytrack auth login --host " + key + "`"
	case errors.As(err, &apiErr) && apiErr.StatusCode == http.StatusForbidden:
		authc.Status, authc.Summary = Fail, "the token is refused (HTTP 403): it may lack the YouTrack scope"
		authc.Fix = "create a token with the scope YouTrack and run `ytrack auth login --host " + key + "`"
	case err != nil:
		authc.Status, authc.Summary = Fail, "cannot check the token: "+why(rctx, err)
		authc.Fix = "run `ytrack auth status --host " + key + " --debug` to see the request"
	default:
		authc.Summary = "the token works"
	}
	checks = append(checks, authc)
	if err != nil {
		return checks, nil
	}
	who := []string{user.Login, user.FullName}

	if !date.IsZero() {
		skew := date.Sub(now)
		clock := Check{ID: "clock@" + key, Status: Pass, Summary: "clock in sync with the host"}
		if skew > maxSkew || skew < -maxSkew {
			dir := "behind"
			if skew < 0 {
				dir, skew = "ahead of", -skew
			}
			clock.Status = Warn
			clock.Summary = fmt.Sprintf("this computer's clock is %s %s the host", skew.Round(time.Second), dir)
			clock.Fix = "turn on network time sync (Linux: timedatectl set-ntp true; macOS and Windows: set the time automatically in the date settings); work item dates and `today` depend on it"
		}
		checks = append(checks, clock)
	}

	lang := Check{ID: "language@" + key, Status: Pass}
	rctx, cancel = call()
	loc, err := adapter.UserLocale(rctx, client)
	cancel()
	switch {
	case err != nil || loc.Locale == "":
		lang.Summary = "UI language unknown"
	case strings.HasPrefix(strings.ToLower(loc.Locale), "en"):
		lang.Summary = "UI language " + loc.Name + " (" + loc.Locale + ")"
	default:
		lang.Summary = "UI language " + loc.Name + " (" + loc.Locale + "): ytrack sends `for:` as `Assignee:`, retries `issue command` with field names, and accepts the names this UI shows"
	}
	checks = append(checks, lang)
	return checks, who
}

// reason is err as a check summary. A request that ran out of timeout, or
// (should it ever strike first) its deadline, Go words as a bare "context
// deadline exceeded": both read as one reason naming the limit.
func reason(ctx context.Context, err error, timeout time.Duration) string {
	if _, ok := errors.AsType[*transport.TimeoutError](err); ok || errors.Is(ctx.Err(), context.DeadlineExceeded) {
		return fmt.Sprintf("no answer within %s (YTRACK_TIMEOUT)", timeout)
	}
	return err.Error()
}

// cloud reports whether h is a YouTrack Cloud address.
func cloud(h hosts.Host) bool {
	name := strings.ToLower(strings.SplitN(h.Key, "/", 2)[0])
	return strings.HasSuffix(name, ".youtrack.cloud") || strings.HasSuffix(name, ".myjetbrains.com")
}
