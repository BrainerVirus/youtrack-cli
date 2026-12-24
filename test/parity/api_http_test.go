package parity

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/pem"
	"fmt"
	"io"
	"log"
	"math/big"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

// TestParityRedirects follows Location headers of every form from a service
// under /youtrack. The token must never reach a place outside it.
func TestParityRedirects(t *testing.T) {
	t.Parallel()
	var location atomic.Value
	rec := &recorder{}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		rec.add(received(r))
		if r.URL.Path == "/youtrack/api/start" {
			w.Header().Set("Location", location.Load().(string))
			w.WriteHeader(http.StatusFound)
		}
	}))
	defer srv.Close()
	host := strings.TrimPrefix(srv.URL, "http://")
	in := invocation{url: srv.URL + "/youtrack", args: []string{"api", "/start"}}
	for _, l := range []string{
		"http://HOST/youtrack/../other/secret", "//HOST/youtrack/../other", "http://HOST/youtrack/api/../../other", "HTTP://HOST/youtrack/./x/../y",
		"/youtrack/../other", "../../other", "../x", "/other", "/youtrack", "/youtrack/", "/youtrackx/y", "?a=b", "", "#x", "/youtrack/x?y#z",
		"http://localhost:1/youtrack/x", "https://HOST/youtrack/x", "http:/youtrack/x", "http:other", "mailto:x", `\\evil\youtrack`, `/youtrack\..\away`,
		"/youtrack/a b", "/youtrack/%zz", "http://[::1", "http://[::1]x/", "http://h:x/", "http://a b/", `http://HOST\@evil/youtrack/x`, "http://h/%%", ":x", "a:b/c", "//", "///x", "http://user:pw@evil/x", "/youtrack/x%2f..%2fy%20z",
	} {
		location.Store(strings.ReplaceAll(l, "HOST", host))
		if l == "/youtrack/x%2f..%2fy%20z" || strings.Contains(l, `\..\`) {
			continue // Refused below: Go follows them.
		}
		each(t, l, rec, in)
	}

	// Go sends the token to these; a server that decodes them could leave
	// /youtrack. A login in a URL would be sent too.
	b := builds(t)
	for l, why := range map[string]string{
		"/youtrack/%2e%2e/other": "outside", "http://HOST/youtrack/%2E./other": "outside", "/youtrack/x%2f..%2f..%2fother": "outside",
		`/youtrack/x/..%5C..%5Cother`: "outside", "/youtrack/..;/other": "outside", "http://user:pw@HOST/youtrack/x": "credentials",
	} {
		t.Run("refused "+l, func(t *testing.T) {
			location.Store(strings.ReplaceAll(l, "HOST", host))
			rec.take()
			o := runAt(t, b.rust, in)
			if got := rec.take(); len(got) != 1 || o.code != 1 || !strings.Contains(o.stderr, "refusing redirect to") || !strings.Contains(o.stderr, why) {
				t.Errorf("exit %d, %d requests, stderr: %s", o.code, len(got), o.stderr)
			}
		})
	}
	for _, path := range []string{"/../../other", "/x/%2e%2e/%2e%2e/%2e%2e/other", srv.URL + "/youtrack/../other"} {
		t.Run("refused path "+path, func(t *testing.T) {
			rec.take()
			o := runAt(t, b.rust, invocation{url: in.url, args: []string{"api", path}})
			if got := rec.take(); len(got) != 0 || o.code != 1 || !strings.Contains(o.stderr, "may lead outside") {
				t.Errorf("exit %d, %d requests, stderr: %s", o.code, len(got), o.stderr)
			}
		})
	}
}

// TestParityRedirectedWrites sends writes to a server that redirects them. Only
// 307 and 308 ask for the write itself again; the others would drop it and
// answer as if it was done.
func TestParityRedirectedWrites(t *testing.T) {
	t.Parallel()
	b := builds(t)
	for _, code := range []int{301, 302, 303, 307, 308} {
		for _, args := range [][]string{
			{"api", "/start", "-X", "POST", "-f", "text=hello"},
			{"api", "/start", "-X", "DELETE"},
			{"api", "/start", "-X", "HEAD"},
			{"api", "/start"},
			{"issue", "comment", "NSR-40", "--body", "hello"},
			{"issue", "delete", "NSR-40", "--yes"},
		} {
			t.Run(fmt.Sprintf("%d %s", code, strings.Join(args, " ")), func(t *testing.T) {
				t.Parallel()
				rec := &recorder{}
				srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
					rec.add(received(r))
					write := r.Method != http.MethodGet && r.Method != http.MethodHead
					if !strings.Contains(r.URL.Path, "/moved") && (write || strings.HasSuffix(r.URL.Path, "/start")) {
						w.Header().Set("Location", "/youtrack/api/moved")
						w.WriteHeader(code)
						return
					}
					_, _ = io.WriteString(w, `{"id":"4-1","idReadable":"NSR-40","text":"hello"}`)
				}))
				defer srv.Close()
				in := invocation{url: srv.URL + "/youtrack", args: args}
				run := func(bin string) (outcome, bool) {
					rec.take()
					o := runAt(t, bin, in)
					o.requests = rec.take()
					return o, slices.ContainsFunc(o.requests, func(r string) bool { return strings.Contains(r, "/moved") })
				}
				want, _ := run(b.golang)
				got, moved := run(b.rust)
				compare(t, got, want)
				write := !slices.Contains(args, "HEAD") && len(args) > 2
				if refused := write && code < 307; refused != (got.code == 1) || refused == moved {
					t.Errorf("exit %d, followed: %v\n%s", got.code, moved, got.stderr)
				}
			})
		}
	}
}

// TestParityPaths compares the request of odd paths given to api.
func TestParityPaths(t *testing.T) {
	t.Parallel()
	rec := &recorder{}
	srv := httptest.NewServer(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) { rec.add(received(r)) }))
	defer srv.Close()
	for _, p := range []string{"", "/", "//", "///", "//x", "/api//", "x//", "/api", "api", "/api/", "?a=b", "a:b/c", "x?y=z#w", "x#y?z", "SRV/yt//x", "SRV/%79t/api/x", "SRV/ytx", "a/b://c", "SRV/yt/%zz", "http://[x]/yt"} {
		p = strings.ReplaceAll(p, "SRV", srv.URL)
		each(t, "path "+strings.ReplaceAll(p, srv.URL, "SRV"), rec, invocation{url: srv.URL + "/yt", args: []string{"api", p}})
	}
	// Dots stay as written where the service has the whole host.
	each(t, "dots", rec, invocation{url: srv.URL, args: []string{"api", "/x/../%2e/y"}})
}

// TestParityDottedService has a service URL with ".." in its path, which is
// sent as it is. What follows it may still not leave the service.
func TestParityDottedService(t *testing.T) {
	t.Parallel()
	b := builds(t)
	rec := &recorder{}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		rec.add(received(r))
		if strings.HasSuffix(r.URL.Path, "/away") {
			// Outside whichever of the paths below the service has.
			w.Header().Set("Location", "/a/../yt/x/%2e%2e/%2e%2e/other")
			w.WriteHeader(http.StatusFound)
		}
	}))
	defer srv.Close()
	for _, path := range []string{"/a/../yt", "/a/%2e%2e/yt", "/./yt", "/yt/.."} {
		in := invocation{url: srv.URL + path, args: []string{"api", "/x"}}
		each(t, path, rec, in)
		rec.take()
		if o := runAt(t, b.rust, in); o.code != 0 || len(rec.take()) != 1 {
			t.Errorf("%s: exit %d, stderr: %s", path, o.code, o.stderr)
		}
		for _, bad := range []string{"/../x", "/%2e%2e/x", "/x/..;/..;/y"} {
			o := runAt(t, b.rust, invocation{url: in.url, args: []string{"api", bad}})
			if got := rec.take(); len(got) != 0 || o.code != 1 || !strings.Contains(o.stderr, "may lead outside") {
				t.Errorf("%s then %s: exit %d, %d requests, stderr: %s", path, bad, o.code, len(got), o.stderr)
			}
		}
		o := runAt(t, b.rust, invocation{url: in.url, args: []string{"api", "/away"}})
		if got := rec.take(); len(got) != 1 || o.code != 1 || !strings.Contains(o.stderr, "refusing redirect to") {
			t.Errorf("%s redirects: exit %d, %d requests, stderr: %s", path, o.code, len(got), o.stderr)
		}
	}
}

// TestParityProxyValues tries values of HTTP_PROXY and NO_PROXY. A proxy that
// is used answers; without one the name does not resolve.
func TestParityProxyValues(t *testing.T) {
	t.Parallel()
	rec := &recorder{}
	proxy := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		rec.add(received(r))
		_, _ = io.WriteString(w, "by proxy")
	}))
	defer proxy.Close()
	b := builds(t)
	address := strings.TrimPrefix(proxy.URL, "http://")
	try := func(name, url string, env ...string) {
		each(t, name, rec, invocation{url: url, env: append(env, "YTRACK_TIMEOUT=2s"), args: []string{"api", "/x"}})
	}
	for _, v := range []string{"socks4://P", "ftp://P", "http://P/path?x#y", "HTTP://P", "u:p@P", "http://a@b@P", "http://u%40:p%3Aw@P", "http://127.0.0.1:99999", "http:127.0.0.1:9", "//P", "/P", "://P"} {
		// These name no host and so mean port 80 of this machine, where the
		// Windows runner has a server that answers when it likes.
		hostless := slices.Contains([]string{"http:127.0.0.1:9", "//P", "/P", "://P"}, v)
		if hostless && runtime.GOOS == "windows" {
			continue
		}
		try("HTTP_PROXY="+v, "http://acme.invalid", "HTTP_PROXY="+strings.ReplaceAll(v, "P", address))
	}
	for _, c := range [][2]string{
		{"acme.invalid.", "."},
		{"acme.invalid.", "acme.invalid"},
		{"acme.invalid.", "acme.invalid."},
		{"acme.invalid", "acme.invalid:0"},
		{"acme.invalid", "acme.invalid:"},
		{"bücher.invalid", "bücher.invalid"},
		{"a.xn--bcher-kva.invalid", ".BÜCHER.invalid"},
		{"acme.invalid", "[*]"},
		{"localhost.", ""},
		{"10.255.255.1:1", "1"},
		{"10.255.255.1:1", "::ffff:10.0.0.0/104"},
		{"10.255.255.1:1", "::/0"},
		{"10.255.255.1:1", "10.0.0.0/33"},
		{"[fd00::1]:1", "[fd00::1]"},
		{"[fd00::1]:1", "[fd00::1]:2"},
		{"[fd00::1]:1", "::ffff:0.0.0.0/96"},
	} {
		try(c[0]+" NO_PROXY="+c[1], "http://"+c[0], "HTTP_PROXY="+proxy.URL, "NO_PROXY="+c[1])
	}
	// Go ignores a value it cannot read and connects directly.
	for _, v := range []string{"http://u%zz:s3cret@P", "P:x", "::1", " http://P", "http://u:s3cret@P\x7f"} {
		t.Run("unreadable "+v, func(t *testing.T) {
			o := runAt(t, b.rust, invocation{url: "http://acme.invalid", env: []string{"HTTP_PROXY=" + strings.ReplaceAll(v, "P", address)}, args: []string{"api", "/x"}})
			if o.code != 1 || !strings.Contains(o.stderr, "invalid proxy address: ") || strings.Contains(o.stderr, "s3cret") || len(rec.take()) > 0 {
				t.Errorf("exit %d, stderr: %s", o.code, o.stderr)
			}
		})
	}
}

// authority is a certificate that signs others.
type authority struct {
	cert *x509.Certificate
	key  *ecdsa.PrivateKey
}

// signed makes a certificate from form, signed by its own key or by another.
func signed(t *testing.T, form *x509.Certificate, by *authority) (authority, []byte) {
	t.Helper()
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	form.SerialNumber = big.NewInt(time.Now().UnixNano())
	form.BasicConstraintsValid = true
	if form.NotAfter.IsZero() {
		form.NotBefore, form.NotAfter = time.Now().Add(-time.Hour), time.Now().Add(time.Hour)
	}
	if by == nil {
		by = &authority{form, key}
	}
	der, err := x509.CreateCertificate(rand.Reader, form, by.cert, &key.PublicKey, by.key)
	if err != nil {
		t.Fatal(err)
	}
	cert, err := x509.ParseCertificate(der)
	if err != nil {
		t.Fatal(err)
	}
	return authority{cert, key}, pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
}

// secure answers over TLS with a certificate and counts the requests.
func secure(t *testing.T, cert tls.Certificate, version uint16) (url string, asked *atomic.Int64) {
	t.Helper()
	asked = &atomic.Int64{}
	srv := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		asked.Add(1)
		_, _ = io.WriteString(w, "secure")
	}))
	srv.Config.ErrorLog = log.New(io.Discard, "", 0)
	srv.TLS = &tls.Config{Certificates: []tls.Certificate{cert}, MinVersion: tls.VersionTLS12, MaxVersion: version}
	srv.StartTLS()
	t.Cleanup(srv.Close)
	return srv.URL, asked
}

// TestParityIssuedCA connects to servers whose certificate is a CA that
// another trusted certificate signed, what `openssl req -x509 -CA` makes.
func TestParityIssuedCA(t *testing.T) {
	t.Parallel()
	b := builds(t)
	loopback := []net.IP{net.IPv4(127, 0, 0, 1)}
	hour := time.Hour
	ca := func(name string) *x509.Certificate {
		return &x509.Certificate{Subject: pkix.Name{CommonName: name}, IsCA: true, KeyUsage: x509.KeyUsageCertSign}
	}
	server := func() *x509.Certificate {
		c := ca("server")
		c.IPAddresses = loopback
		return c
	}
	with := func(c *x509.Certificate, change func(*x509.Certificate)) *x509.Certificate {
		change(c)
		return c
	}
	for _, c := range []struct {
		name string
		root *x509.Certificate
		leaf *x509.Certificate
		// trusts replaces the root in the store.
		trusts *x509.Certificate
		// itself has the server's certificate trusted, and not its issuer.
		itself  bool
		refused bool
		// loose accepts another error text than Go's.
		loose bool
	}{
		{name: "signed by a trusted CA", root: ca("root"), leaf: server()},
		{name: "trusted itself, not its issuer", root: ca("root"), leaf: server(), itself: true},
		{name: "another CA of that name is trusted", root: ca("root"), leaf: server(), trusts: ca("root"), refused: true, loose: true},
		{name: "another CA is trusted", root: ca("root"), leaf: server(), trusts: ca("other"), refused: true},
		{name: "the issuer has expired", root: with(ca("root"), func(c *x509.Certificate) {
			c.NotBefore, c.NotAfter = time.Now().Add(-2*hour), time.Now().Add(-hour)
		}), leaf: server(), refused: true, loose: true},
		{name: "the issuer is not valid yet", root: with(ca("root"), func(c *x509.Certificate) {
			c.NotBefore, c.NotAfter = time.Now().Add(hour), time.Now().Add(2*hour)
		}), leaf: server(), refused: true, loose: true},
		{name: "the issuer is not a CA", root: with(ca("root"), func(c *x509.Certificate) { c.IsCA, c.KeyUsage = false, x509.KeyUsageDigitalSignature }), leaf: server(), refused: true, loose: true},
		{name: "the issuer may not sign", root: with(ca("root"), func(c *x509.Certificate) { c.KeyUsage = x509.KeyUsageDigitalSignature }), leaf: server(), refused: true, loose: true},
		{name: "the issuer is for clients", root: with(ca("root"), func(c *x509.Certificate) { c.ExtKeyUsage = []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth} }), leaf: server(), refused: true, loose: true},
		{name: "for another address", root: ca("root"), leaf: with(server(), func(c *x509.Certificate) { c.IPAddresses = []net.IP{net.IPv4(10, 0, 0, 1)} }), refused: true},
		{name: "for clients", root: ca("root"), leaf: with(server(), func(c *x509.Certificate) { c.ExtKeyUsage = []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth} }), refused: true},
		{name: "expired", root: ca("root"), leaf: with(server(), func(c *x509.Certificate) {
			c.NotBefore, c.NotAfter = time.Now().Add(-2*hour), time.Now().Add(-hour)
		}), refused: true, loose: true},
	} {
		t.Run(c.name, func(t *testing.T) {
			root, store := signed(t, c.root, nil)
			if c.trusts != nil {
				_, store = signed(t, c.trusts, nil)
			}
			leaf, own := signed(t, c.leaf, &root)
			if c.itself {
				store = own
			}
			url, asked := secure(t, tls.Certificate{Certificate: [][]byte{leaf.cert.Raw}, PrivateKey: leaf.key}, 0)
			file := filepath.Join(t.TempDir(), "store.pem")
			if err := os.WriteFile(file, store, 0o600); err != nil {
				t.Fatal(err)
			}
			in := invocation{url: url, env: []string{"SSL_CERT_FILE=" + file, "SSL_CERT_DIR=" + t.TempDir()}, args: []string{"api", "/x"}}
			want := runAt(t, b.golang, in)
			asked.Store(0)
			got := runAt(t, b.rust, in)
			if c.loose {
				got.stderr = want.stderr
			}
			compare(t, got, want)
			if refused := got.code != 0; refused != c.refused || refused == (asked.Load() > 0) {
				t.Errorf("refused %v, want %v; %d requests; Go says: %s", refused, c.refused, asked.Load(), want.stderr)
			}
		})
	}
	// The server's certificate was renewed with the same key, and the store has
	// the old one.
	old, store := signed(t, server(), nil)
	form := server()
	form.SerialNumber, form.BasicConstraintsValid = big.NewInt(5), true
	form.NotBefore, form.NotAfter = time.Now().Add(-hour), time.Now().Add(hour)
	der, err := x509.CreateCertificate(rand.Reader, form, form, &old.key.PublicKey, old.key)
	if err != nil {
		t.Fatal(err)
	}
	t.Run("another certificate of the same name and key is trusted", func(t *testing.T) {
		url, asked := secure(t, tls.Certificate{Certificate: [][]byte{der}, PrivateKey: old.key}, 0)
		file := filepath.Join(t.TempDir(), "store.pem")
		if err := os.WriteFile(file, store, 0o600); err != nil {
			t.Fatal(err)
		}
		in := invocation{url: url, env: []string{"SSL_CERT_FILE=" + file, "SSL_CERT_DIR=" + t.TempDir()}, args: []string{"api", "/x"}}
		got := runAt(t, b.rust, in)
		compare(t, got, runAt(t, b.golang, in))
		if got.code != 1 || asked.Load() > 0 {
			t.Errorf("exit %d, %d requests", got.code, asked.Load())
		}
	})

	// An issuer with name constraints for another kind of name.
	root, limited := signed(t, with(ca("root"), func(c *x509.Certificate) { c.PermittedDNSDomains = []string{"example.org"} }), nil)
	leaf, _ := signed(t, server(), &root)
	url, asked := secure(t, tls.Certificate{Certificate: [][]byte{leaf.cert.Raw}, PrivateKey: leaf.key}, 0)
	file := filepath.Join(t.TempDir(), "store.pem")
	if err := os.WriteFile(file, limited, 0o600); err != nil {
		t.Fatal(err)
	}
	in := invocation{url: url, env: []string{"SSL_CERT_FILE=" + file, "SSL_CERT_DIR=" + t.TempDir()}, args: []string{"api", "/x"}}
	got := runAt(t, b.rust, in)
	compare(t, got, runAt(t, b.golang, in))
	if got.code != 0 || asked.Load() != 2 {
		t.Errorf("name constraints: exit %d, %d requests", got.code, asked.Load())
	}
}

// TestParityStolenCertificate connects to servers that show a trusted
// certificate without having its key, which only the handshake's signature
// tells.
func TestParityStolenCertificate(t *testing.T) {
	t.Parallel()
	b := builds(t)
	cert, text := certificate{ca: true, from: -time.Hour, to: time.Hour, ips: []net.IP{net.IPv4(127, 0, 0, 1)}}.own(t)
	thief, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	// rustls cannot read this one, so the check is made here.
	root := authorityOf("root", nil)
	odd := serverOf(root, alternatives(), purposes(forServers), criticalPolicy)
	text = append(text, pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: root.der()})...)
	store := filepath.Join(t.TempDir(), "store.pem")
	if err := os.WriteFile(store, text, 0o600); err != nil {
		t.Fatal(err)
	}
	for _, version := range []uint16{tls.VersionTLS12, tls.VersionTLS13} {
		for name, shown := range map[string]tls.Certificate{
			"with the key": cert, "without": {Certificate: cert.Certificate, PrivateKey: thief},
			"with the key, a critical policy": {Certificate: [][]byte{odd.der()}, PrivateKey: odd.key}, "without, a critical policy": {Certificate: [][]byte{odd.der()}, PrivateKey: thief},
		} {
			t.Run(tls.VersionName(version)+" "+name, func(t *testing.T) {
				url, asked := secure(t, shown, version)
				in := invocation{url: url, env: []string{"SSL_CERT_FILE=" + store, "SSL_CERT_DIR=" + t.TempDir()}, args: []string{"api", "/x"}}
				for _, bin := range []string{b.golang, b.rust} {
					asked.Store(0)
					o := runAt(t, bin, in)
					if good := shown.PrivateKey != any(thief); (o.code == 0) != good || (asked.Load() > 0) != good {
						t.Errorf("%s: exit %d, %d requests, stderr: %s", bin, o.code, asked.Load(), o.stderr)
					}
				}
			})
		}
	}
}

// TestParityDowngrade follows a redirect from https to http on the same
// address, and one to https from http.
func TestParityDowngrade(t *testing.T) {
	t.Parallel()
	b := builds(t)
	var asked atomic.Int64
	plain := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		asked.Add(1)
		http.Redirect(w, r, "https://"+r.Host+"/api/y", http.StatusFound)
	}))
	defer plain.Close()
	cert, text := certificate{ca: true, from: -time.Hour, to: time.Hour, ips: []net.IP{net.IPv4(127, 0, 0, 1)}}.own(t)
	srv := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		asked.Add(1)
		http.Redirect(w, r, "http://"+r.Host+"/api/y", http.StatusFound)
	}))
	srv.TLS = &tls.Config{Certificates: []tls.Certificate{cert}, MinVersion: tls.VersionTLS12}
	srv.StartTLS()
	defer srv.Close()
	store := filepath.Join(t.TempDir(), "store.pem")
	if err := os.WriteFile(store, text, 0o600); err != nil {
		t.Fatal(err)
	}
	for url, why := range map[string]string{plain.URL: "refusing redirect to https", srv.URL: "refusing redirect from https"} {
		in := invocation{url: url, env: []string{"SSL_CERT_FILE=" + store}, args: []string{"api", "/x"}}
		want := runAt(t, b.golang, in)
		asked.Store(0)
		got := runAt(t, b.rust, in)
		compare(t, got, want)
		if !strings.Contains(got.stderr, why) || asked.Load() != 1 {
			t.Errorf("%d requests, stderr: %s", asked.Load(), got.stderr)
		}
	}
}

// TestParityTokenWarning sends YTRACK_TOKEN to a default host that is not
// logged in, which deserves a warning, and to one that only an issue URL names,
// which is refused.
func TestParityTokenWarning(t *testing.T) {
	t.Parallel()
	var asked atomic.Int64
	srv := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { asked.Add(1) }))
	defer srv.Close()
	b := builds(t)
	home := t.TempDir()
	if err := os.MkdirAll(filepath.Join(home, "ytrack"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(home, "ytrack", "hosts.yml"), []byte("default_host: "+srv.URL+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, c := range []struct {
		say  string
		sent bool
		args []string
	}{
		{"sending YTRACK_TOKEN to ", true, []string{"api", "/x"}},
		{"refusing to send YTRACK_TOKEN to ", false, []string{"issue", "view", srv.URL + "/issue/APP-1"}},
	} {
		in := invocation{url: srv.URL, env: []string{"YTRACK_HOST=", "XDG_CONFIG_HOME=" + home}, args: c.args}
		want := runAt(t, b.golang, in)
		asked.Store(0)
		got := runAt(t, b.rust, in)
		compare(t, got, want)
		if !strings.Contains(got.stderr, c.say) || (asked.Load() > 0) != c.sent {
			t.Errorf("%d requests, stderr: %s", asked.Load(), got.stderr)
		}
	}
}

// TestParityHeads sends response heads and header values past the usual.
func TestParityHeads(t *testing.T) {
	t.Parallel()
	rec := &recorder{}
	raw := func(w http.ResponseWriter, text string) {
		c, _, err := http.NewResponseController(w).Hijack()
		if err != nil {
			return
		}
		_, _ = io.WriteString(c, text)
		_ = c.Close()
	}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		rec.add(received(r))
		size, _ := strconv.Atoi(r.URL.Query().Get("size"))
		w.Header().Set("Date", "today")
		switch r.URL.Path {
		case "/api/hints":
			raw(w, "HTTP/1.1 103 Early Hints\r\nLink: <a>\r\n\r\nHTTP/1.1 200 Fine\r\nContent-Length: 2\r\n\r\nok")
		case "/api/upgrade":
			raw(w, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: x\r\nConnection: Upgrade\r\n\r\n")
		default:
			w.Header().Set("X-Long", strings.Repeat("a", size))
			w.Header().Set("X-Text", "é")
			_, _ = io.WriteString(w, "ok")
		}
	}))
	defer srv.Close()
	for _, line := range []string{"x?size=70000", "x?size=2000000", "x?size=1 -i", "hints -i", "upgrade -i", "x -H X-A:é", "x -H X-A:a\x01b", "x -H X-A:a\tb", "x -H X-A:a\x7f"} {
		each(t, strconv.Quote(line), rec, invocation{url: srv.URL, args: append([]string{"api"}, strings.Split(line, " ")...)})
	}
}

// TestParityRetryAfter gives dates in the three forms HTTP allows, all too far
// away to wait for, and some that are no date. Go tries again only then. The
// longest wait is 30 seconds.
func TestParityRetryAfter(t *testing.T) {
	t.Parallel()
	for _, v := range []string{"Friday, 01-Jan-60 00:00:00 GMT", "Fri Jan  1 00:00:00 2100", "Fri, 01 Jan 2100 00:00:00 GMT", "Fri, 01 Jan 99999999999999999 00:00:00 GMT", "Fri, 99999999999999999 Jan 2030 00:00:00 GMT", "Fri, 01 Jan 2100 00:00:00 UTC", "31", "1"} {
		t.Run(v, func(t *testing.T) {
			t.Parallel()
			rec := &recorder{}
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				rec.add(received(r))
				w.Header().Set("Retry-After", v)
				w.WriteHeader(http.StatusTooManyRequests)
			}))
			defer srv.Close()
			each(t, "429", rec, invocation{url: srv.URL, args: []string{"api", "/x"}})
		})
	}
}

// TestParityTimeoutOfRedirects has a server that takes 400 ms for each of six
// redirects: the timeout is for all of them.
func TestParityTimeoutOfRedirects(t *testing.T) {
	b := builds(t)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		time.Sleep(400 * time.Millisecond)
		n, _ := strconv.Atoi(r.URL.Query().Get("n"))
		if n < 6 {
			http.Redirect(w, r, "/api/x?n="+strconv.Itoa(n+1), http.StatusFound)
		}
	}))
	defer srv.Close()
	in := invocation{url: srv.URL, env: []string{"YTRACK_TIMEOUT=1s"}, args: []string{"api", "/x"}}
	got := runAt(t, b.rust, in)
	compare(t, got, runAt(t, b.golang, in))
	if got.code != 1 {
		t.Errorf("exit %d", got.code)
	}
}

// TestParityMemory runs filters that need little memory when nothing is copied
// or counted ahead, under a limit of 3 GB of address space.
func TestParityMemory(t *testing.T) {
	if runtime.GOOS != "linux" {
		t.Skip("ulimit -v is only enforced on Linux")
	}
	shell, err := exec.LookPath("sh")
	if err != nil {
		t.Skip(err)
	}
	b := builds(t)
	url := docServer(t, map[string]string{"/api/doc": document})
	nested := func(open, inner, closing string, n int) string {
		return strings.Repeat(open, n) + inner + strings.Repeat(closing, n)
	}
	for name, args := range map[string][]string{
		"nested strings":   {"--jq", nested(`"\(`, "1", `)"`, 4000)},
		"nested indexes":   {"--jq", nested(".a[", "0", "]?", 4000)},
		"a huge range":     {"--template", "{{range 1000000000}}{{break}}{{end}}x"},
		"the largest":      {"--template", "{{range $i := 9223372036854775807}}{{if eq $i 3}}{{break}}{{end}}{{$i}}{{end}}"},
		"a huge precision": {"--template", `{{printf "%.1000000f|%.99999999f|%1000000d|%.70000e" 1.5 1.5 7 2.5 | len}}`},
	} {
		t.Run(name, func(t *testing.T) {
			run := func(bin string) outcome {
				line := []string{"-c", `ulimit -v 3000000; exec "$@"`, "sh", bin, "api", "/doc?fields=x"}
				return runAt(t, shell, invocation{url: url, args: append(line, args...)})
			}
			compare(t, run(b.rust), runAt(t, b.golang, invocation{url: url, args: append([]string{"api", "/doc?fields=x"}, args...)}))
		})
	}
}

// TestParityShapes answers commands with JSON of another shape, or none.
func TestParityShapes(t *testing.T) {
	t.Parallel()
	for _, body := range []string{"", " ", "<html>", `[{"idReadable":`, `[{]`, "nope", `"`, "[1,]", "[] trailing"} {
		rec := &recorder{}
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			w.Header().Set("Content-Type", "application/json")
			_, _ = io.WriteString(w, body)
		}))
		each(t, strconv.Quote(body), rec, invocation{url: srv.URL, args: []string{"issue", "list"}})
		srv.Close()
	}
}

// TestParityPlainServer asks a server without TLS over https, which is what a
// wrong scheme in a login or an issue URL does.
func TestParityPlainServer(t *testing.T) {
	t.Parallel()
	rec := &recorder{}
	srv := httptest.NewServer(http.NotFoundHandler())
	defer srv.Close()
	url := strings.Replace(srv.URL, "http://", "https://", 1)
	for _, args := range [][]string{{"api", "/x"}, {"api", "/x", "-X", "POST"}, {"issue", "list"}, {"auth", "status"}} {
		each(t, strings.Join(args, " "), rec, invocation{url: url, args: args})
	}
}
