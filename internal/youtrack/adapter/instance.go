package adapter

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/transport"
)

// ServerConfig is what an instance says about itself.
type ServerConfig struct {
	Version string `json:"version"`
	Build   string `json:"build"`
}

// InstanceConfig returns the instance's YouTrack version and build
// (GET /api/config, which /api/openapi.json does not describe).
func InstanceConfig(ctx context.Context, c *transport.Client) (ServerConfig, error) {
	var sc ServerConfig
	err := c.GetJSON(ctx, "/api/config?fields=version,build", &sc)
	return sc, err
}

// Locale is a YouTrack UI language (LocaleDescriptor).
type Locale struct {
	// Locale is the code, e.g. en_US or de_DE.
	Locale   string `json:"locale"`
	Language string `json:"language"`
	Name     string `json:"name"`
}

// UserLocale returns the UI language of the token's account, which is the
// language YouTrack reads command and search keywords in.
func UserLocale(ctx context.Context, c *transport.Client) (Locale, error) {
	var p struct {
		Locale *Locale `json:"locale"`
	}
	err := c.GetJSON(ctx, "/api/users/me/profiles/general?fields=locale(locale,language,name)", &p)
	if p.Locale == nil {
		return Locale{}, err
	}
	return *p.Locale, err
}

// CurrentUserAt is CurrentUser that also returns the server's clock, from
// the response's Date header (zero when the header is missing).
func CurrentUserAt(ctx context.Context, c *transport.Client) (User, time.Time, error) {
	var u User
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, c.URL("/api/users/me?fields=login,fullName"), nil)
	if err != nil {
		return u, time.Time{}, err
	}
	req.Header.Set("Accept", "application/json")
	resp, err := c.Do(req)
	if err != nil {
		return u, time.Time{}, err
	}
	defer func() { _ = resp.Body.Close() }()
	date, _ := http.ParseTime(resp.Header.Get("Date"))
	if err := c.CheckResponse(resp); err != nil {
		return u, date, err
	}
	if err := json.NewDecoder(resp.Body).Decode(&u); err != nil {
		return u, date, fmt.Errorf("decoding /api/users/me response: %w", err)
	}
	return u, date, nil
}
