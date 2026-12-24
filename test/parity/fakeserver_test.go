// Package parity serves cmdtest's fake YouTrack on a real port, so the Go and
// Rust binaries can be run against the same server and compared.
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
	"math/big"
	"net"
	"net/http/httptest"
	"os"
	"os/signal"
	"strconv"
	"testing"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
)

// TestServe prints the server's URL and token, then serves until interrupted.
// It is skipped unless PARITY_SERVE is set. PARITY_ISSUES replaces the sample
// issues with that many generated ones. PARITY_TLS_CERT serves HTTPS and writes
// its CA certificate to that file.
func TestServe(t *testing.T) {
	if os.Getenv("PARITY_SERVE") == "" {
		t.Skip("set PARITY_SERVE=1 to serve")
	}
	yt := cmdtest.NewFakeYouTrack(t, "")
	yt.SeedSampleIssues()
	yt.SeedSampleProjects()
	yt.SeedSampleWorkItems()
	yt.SeedSampleAttachments()
	yt.SeedSampleHistory()
	if n, _ := strconv.Atoi(os.Getenv("PARITY_ISSUES")); n > 0 {
		yt.SeedIssues(n)
	}
	url := yt.URL()
	if pemFile := os.Getenv("PARITY_TLS_CERT"); pemFile != "" {
		cert, ca := issue(t)
		srv := httptest.NewUnstartedServer(yt.Server.Config.Handler)
		srv.TLS = &tls.Config{Certificates: []tls.Certificate{cert}, MinVersion: tls.VersionTLS12}
		srv.StartTLS()
		defer srv.Close()
		if err := os.WriteFile(pemFile, ca, 0o600); err != nil {
			t.Fatal(err)
		}
		url = srv.URL
	}
	fmt.Printf("READY %s %s\n", url, yt.Token)
	stop := make(chan os.Signal, 1)
	signal.Notify(stop, os.Interrupt)
	<-stop
}

// issue returns a certificate for 127.0.0.1 and the PEM of the CA that signed
// it. httptest's own certificate is a CA used as a server certificate, which
// rustls refuses.
func issue(t *testing.T) (tls.Certificate, []byte) {
	t.Helper()
	key := func() *ecdsa.PrivateKey {
		k, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
		if err != nil {
			t.Fatal(err)
		}
		return k
	}
	sign := func(c, parent *x509.Certificate, pub *ecdsa.PublicKey, by *ecdsa.PrivateKey) []byte {
		c.NotBefore, c.NotAfter = time.Now().Add(-time.Hour), time.Now().Add(24*time.Hour)
		der, err := x509.CreateCertificate(rand.Reader, c, parent, pub, by)
		if err != nil {
			t.Fatal(err)
		}
		return der
	}
	caKey, leafKey := key(), key()
	ca := &x509.Certificate{
		SerialNumber: big.NewInt(1), Subject: pkix.Name{CommonName: fmt.Sprintf("ytrack parity CA %d", os.Getpid())},
		IsCA: true, BasicConstraintsValid: true, KeyUsage: x509.KeyUsageCertSign,
	}
	leaf := &x509.Certificate{
		SerialNumber: big.NewInt(2), Subject: pkix.Name{CommonName: "127.0.0.1"}, IPAddresses: []net.IP{net.IPv4(127, 0, 0, 1)},
		KeyUsage: x509.KeyUsageDigitalSignature, ExtKeyUsage: []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
	}
	caDER := sign(ca, ca, &caKey.PublicKey, caKey)
	leafDER := sign(leaf, ca, &leafKey.PublicKey, caKey)
	return tls.Certificate{Certificate: [][]byte{leafDER}, PrivateKey: leafKey}, pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: caDER})
}
