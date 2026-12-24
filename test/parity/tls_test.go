package parity

import (
	"bytes"
	"crypto"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509/pkix"
	"encoding/asn1"
	"encoding/pem"
	"fmt"
	"io"
	"log"
	"maps"
	mathrand "math/rand/v2"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

// forged is a certificate written byte by byte, because x509.CreateCertificate
// makes no broken ones.
type forged struct {
	name, issuer string
	// key is its own key, by the one that signs it.
	key, by *ecdsa.PrivateKey
	// version is 3 when it is 0.
	version  int
	serial   int64
	from, to time.Duration
	exts     []pkix.Extension
	// subject replaces the name.
	subject []byte
	// signer replaces the name of the issuer.
	signer []byte
	// spki replaces the public key.
	spki []byte
	// text replaces both dates.
	text []byte
	// other is another algorithm in the signed part than outside it.
	other bool
	// spoiled has a signature that does not match.
	spoiled bool
	// garbled has bits of one byte changed before it is signed: which byte, and
	// which bits.
	garbled [2]int
	// tail follows the certificate.
	tail []byte
}

// tlv is a DER element.
func tlv(tag byte, parts ...[]byte) []byte {
	body := bytes.Join(parts, nil)
	n := len(body)
	switch {
	case n < 0x80:
		return append([]byte{tag, byte(n)}, body...)
	case n < 0x100:
		return append([]byte{tag, 0x81, byte(n)}, body...)
	}
	return append([]byte{tag, 0x82, byte(n >> 8), byte(n)}, body...)
}

func marshal(v any) []byte {
	b, err := asn1.Marshal(v)
	if err != nil {
		panic(err)
	}
	return b
}

func newKey() *ecdsa.PrivateKey {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		panic(err)
	}
	return key
}

func (f forged) der() []byte {
	named := func(s string) []byte {
		return tlv(0x30, tlv(0x31, tlv(0x30, []byte{6, 3, 0x55, 4, 3}, tlv(0x0C, []byte(s)))))
	}
	algorithm := tlv(0x30, marshal(asn1.ObjectIdentifier{1, 2, 840, 10045, 4, 3, 2}))
	inner := algorithm
	if f.other {
		inner = tlv(0x30, marshal(asn1.ObjectIdentifier{1, 2, 840, 10045, 4, 3, 3}))
	}
	subject := f.subject
	if subject == nil {
		subject = named(f.name)
	}
	signer := f.signer
	if signer == nil {
		signer = named(f.issuer)
	}
	spki := f.spki
	if spki == nil {
		point, err := f.key.PublicKey.Bytes()
		if err != nil {
			panic(err)
		}
		curve := tlv(0x30, marshal(asn1.ObjectIdentifier{1, 2, 840, 10045, 2, 1}), marshal(asn1.ObjectIdentifier{1, 2, 840, 10045, 3, 1, 7}))
		spki = tlv(0x30, curve, tlv(3, []byte{0}, point))
	}
	dates := f.text
	if dates == nil {
		at := func(d time.Duration) []byte {
			return tlv(0x17, []byte(time.Now().Add(d).UTC().Format("060102150405Z")))
		}
		dates = slices.Concat(at(f.from), at(f.to))
	}
	var parts [][]byte
	version := f.version
	if version == 0 {
		version = 3
	}
	if version != 1 {
		parts = append(parts, tlv(0xA0, marshal(version-1)))
	}
	parts = append(parts, marshal(f.serial), inner, signer, tlv(0x30, dates), subject, spki)
	if len(f.exts) > 0 {
		var all []byte
		for _, e := range f.exts {
			all = append(all, marshal(e)...)
		}
		parts = append(parts, tlv(0xA3, tlv(0x30, all)))
	}
	signed := tlv(0x30, parts...)
	signed[f.garbled[0]%len(signed)] ^= byte(f.garbled[1])
	sum := sha256.Sum256(signed)
	if f.spoiled {
		sum[0] ^= 1
	}
	signature, err := f.by.Sign(rand.Reader, sum[:], crypto.SHA256)
	if err != nil {
		panic(err)
	}
	return append(tlv(0x30, signed, algorithm, tlv(3, []byte{0}, signature)), f.tail...)
}

func extension(id string, critical bool, value ...[]byte) pkix.Extension {
	var oid asn1.ObjectIdentifier
	for part := range strings.SplitSeq(id, ".") {
		n, _ := strconv.Atoi(part)
		oid = append(oid, n)
	}
	return pkix.Extension{Id: oid, Critical: critical, Value: bytes.Join(value, nil)}
}

// basic is the basic constraints of a CA or another certificate, without a
// limit when below is negative.
func basic(ca bool, below int) pkix.Extension {
	var parts []byte
	if ca {
		parts = tlv(1, []byte{0xFF})
	}
	if below >= 0 {
		parts = append(parts, marshal(below)...)
	}
	return extension("2.5.29.19", true, tlv(0x30, parts))
}

func usage(bits ...byte) pkix.Extension {
	return extension("2.5.29.15", true, tlv(3, append([]byte{0}, bits...)))
}

const (
	forServers = "1.3.6.1.5.5.7.3.1"
	forClients = "1.3.6.1.5.5.7.3.2"
)

func purposes(ids ...string) pkix.Extension {
	var list []byte
	for _, id := range ids {
		list = append(list, marshal(extension(id, false).Id)...)
	}
	return extension("2.5.29.37", false, tlv(0x30, list))
}

// Tags of names in alternative names and constraints.
const (
	email byte = 0x81
	host  byte = 0x82
	uri   byte = 0x86
	ip    byte = 0x87
)

func called(tag byte, name string) []byte { return tlv(tag, []byte(name)) }

// alternatives always include the loopback address, which the tests ask for.
func alternatives(names ...[]byte) pkix.Extension {
	return extension("2.5.29.17", false, tlv(0x30, called(ip, "\x7f\x00\x00\x01"), bytes.Join(names, nil)))
}

func limits(permitted, excluded []byte) pkix.Extension {
	var parts []byte
	if permitted != nil {
		parts = append(parts, tlv(0xA0, tlv(0x30, permitted))...)
	}
	if excluded != nil {
		parts = append(parts, tlv(0xA1, tlv(0x30, excluded))...)
	}
	return extension("2.5.29.30", true, tlv(0x30, parts))
}

// authorityOf is a CA that issuer signed, or itself when that is nil.
func authorityOf(name string, issuer *forged, exts ...pkix.Extension) *forged {
	c := &forged{name: name, issuer: name, key: newKey(), serial: 7, from: -time.Hour, to: time.Hour, exts: append([]pkix.Extension{basic(true, -1), usage(0x06)}, exts...)}
	c.by = c.key
	if issuer != nil {
		c.issuer, c.by = issuer.name, issuer.key
	}
	return c
}

func serverOf(issuer *forged, exts ...pkix.Extension) *forged {
	if exts == nil {
		exts = []pkix.Extension{alternatives(), purposes(forServers)}
	}
	return &forged{name: "server", issuer: issuer.name, key: newKey(), by: issuer.key, serial: 8, from: -time.Hour, to: time.Hour, exts: exts}
}

// accepted runs a command of each build against a server that sends chain, and
// reports which of them sent the request.
func accepted(t *testing.T, store [][]byte, key *ecdsa.PrivateKey, chain ...[]byte) (golang, rust bool, say string) {
	t.Helper()
	b := builds(t)
	file := filepath.Join(t.TempDir(), "store.pem")
	var text []byte
	for _, der := range store {
		text = append(text, pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})...)
	}
	if err := os.WriteFile(file, text, 0o600); err != nil {
		t.Fatal(err)
	}
	var asked atomic.Int64
	// Not httptest, which cannot serve a certificate that Go cannot parse.
	listener, err := tls.Listen("tcp", "127.0.0.1:0", &tls.Config{Certificates: []tls.Certificate{{Certificate: chain, PrivateKey: key}}, MinVersion: tls.VersionTLS12})
	if err != nil {
		t.Fatal(err)
	}
	srv := &http.Server{ErrorLog: log.New(io.Discard, "", 0), ReadHeaderTimeout: time.Minute, Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") == "Bearer "+fakeToken {
			asked.Add(1)
		}
		_, _ = io.WriteString(w, "secure")
	})}
	go func() { _ = srv.Serve(listener) }()
	defer func() { _ = srv.Close() }()
	in := invocation{url: "https://" + listener.Addr().String(), env: []string{"SSL_CERT_FILE=" + file, "SSL_CERT_DIR=" + t.TempDir()}, args: []string{"api", "/x"}}
	try := func(bin string) bool {
		asked.Store(0)
		o := runAt(t, bin, in)
		say += o.stderr
		if sent := asked.Load() > 0; sent != (o.code == 0) || o.code > 1 {
			t.Errorf("%s: exit %d, %d requests, stderr: %s", bin, o.code, asked.Load(), o.stderr)
		}
		return asked.Load() > 0
	}
	golang = try(b.golang)
	rust = try(b.rust)
	return golang, rust, say
}

// flaws spoil a certificate wherever it is in a chain: Go cannot parse it, or
// finds it invalid.
var flaws = map[string]func(*forged){
	"expired":             func(f *forged) { f.from, f.to = -2*time.Hour, -time.Hour },
	"not valid yet":       func(f *forged) { f.from, f.to = time.Hour, 2*time.Hour },
	"critical extension":  having(extension("1.2.3.4", true, []byte{5, 0})),
	"critical of 2.5.29":  having(extension("2.5.29.99", true, []byte{5, 0})),
	"wrong signature":     func(f *forged) { f.spoiled = true },
	"negative serial":     func(f *forged) { f.serial = -5 },
	"duplicate extension": having(extension("1.2.3.4", false), extension("1.2.3.4", false)),
	"two algorithms":      func(f *forged) { f.other = true },
	"version 4":           func(f *forged) { f.version = 4 },
	"text after it":       func(f *forged) { f.tail = []byte{5, 0} },
	"no such day": func(f *forged) {
		f.text = slices.Concat(tlv(0x17, []byte("200230000000Z")), tlv(0x17, []byte("400101000000Z")))
	},
	"no such hour": func(f *forged) {
		f.text = slices.Concat(tlv(0x17, []byte("200101240000Z")), tlv(0x17, []byte("400101000000Z")))
	},
	"no such month": func(f *forged) {
		f.text = slices.Concat(tlv(0x17, []byte("201301000000Z")), tlv(0x17, []byte("400101000000Z")))
	},
	"no digit in a date": func(f *forged) {
		f.text = slices.Concat(tlv(0x17, []byte("200:01000000Z")), tlv(0x17, []byte("400101000000Z")))
	},
	"long form of a length": having(extension("1.3.6.1.5.5.7.1.1", false, []byte{0x30, 0x81, 0})),
	"padded number":         having(extension("2.5.29.54", false, []byte{2, 2, 0, 1})),
	"huge number":           having(extension("2.5.29.54", false, tlv(2, bytes.Repeat([]byte{1}, 9)))),
	"names":                 having(extension("2.5.29.17", false, []byte{1, 2})),
	"email name":            having(alternatives(called(email, "\xff"))),
	"host name":             having(alternatives(called(host, "\xc3\xa9"))),
	"URI name":              having(alternatives(called(uri, "http://a b/%zz"))),
	"URI name not ASCII":    having(alternatives(called(uri, "http://a/\xc3\xa9"))),
	"URI host":              having(alternatives(called(uri, "http://a..b/"))),
	"address of 3 bytes":    having(alternatives(called(ip, "abc"))),
	"mapped address":        having(alternatives(called(ip, strings.Repeat("\x00", 10)+"\xff\xff\x7f\x00\x00\x01"))),
	"critical names":        having(extension("2.5.29.17", true, tlv(0x30, called(0x88, "\x2a")))),
	"key usage":             having(extension("2.5.29.15", false, []byte{5, 0})),
	"no key usage bits":     having(extension("2.5.29.15", false, []byte{3, 1, 5})),
	"long tag":              having(alternatives(tlv(0x9F, []byte("a")))),
	"name of the issuer":    func(f *forged) { f.signer = tlv(0x30, []byte{5, 0}) },
	"RSA of 8200 bits":      key(rsaID, []byte{5, 0}, string(tlv(0x30, tlv(2, bytes.Repeat([]byte{1}, 1025)), tlv(2, []byte{3})))),
	"key usage bits":        having(extension("2.5.29.15", false, []byte{3, 2, 1, 5})),
	"basic constraints":     having(extension("2.5.29.19", false, []byte{5, 0})),
	"basic boolean":         having(extension("2.5.29.19", false, tlv(0x30, []byte{1, 1, 1}))),
	"negative length":       having(extension("2.5.29.19", false, tlv(0x30, []byte{1, 1, 0xFF, 2, 1, 0xFF}))),
	"purposes":              having(extension("2.5.29.37", false, []byte{5, 0})),
	"purpose":               having(extension("2.5.29.37", false, tlv(0x30, tlv(6, []byte{0x80, 1})))),
	"huge purpose":          having(extension("2.5.29.37", false, tlv(0x30, tlv(6, []byte{0x2A, 0x90, 0x80, 0x80, 0x80, 0})))),
	"cut purpose":           having(extension("2.5.29.37", false, tlv(0x30, tlv(6, []byte{0x2A, 0x80 | 1})))),
	"for clients":           having(purposes(forClients)),
	"for nobody known":      having(purposes("1.2.3.4")),
	"policies":              having(extension("2.5.29.32", false, []byte{1, 2})),
	"policy twice":          having(extension("2.5.29.32", false, tlv(0x30, tlv(0x30, []byte{6, 1, 0x2A}), tlv(0x30, []byte{6, 1, 0x2A})))),
	"policy number":         having(extension("2.5.29.32", false, tlv(0x30, tlv(0x30, []byte{6, 2, 0x2A, 0x81})))),
	"padded policy":         having(extension("2.5.29.32", false, tlv(0x30, tlv(0x30, []byte{6, 3, 0x2A, 0x80, 1})))),
	"policy mappings":       having(extension("2.5.29.33", false, tlv(0x30, tlv(0x30, []byte{6, 1, 0x2A})))),
	"policy constraints":    having(extension("2.5.29.36", false, tlv(0x30, []byte{0x80, 0}))),
	"policy mapping limit":  having(extension("2.5.29.36", false, tlv(0x30, []byte{0x81, 0}))),
	"any policy":            having(extension("2.5.29.54", false, []byte{5, 0})),
	"key ID":                having(extension("2.5.29.14", false, []byte{1, 2})),
	"critical key ID":       having(extension("2.5.29.14", true, []byte{4, 1, 1})),
	"issuer's key ID":       having(extension("2.5.29.35", false, []byte{1, 2})),
	"critical issuer's ID":  having(extension("2.5.29.35", true, tlv(0x30, []byte{0x80, 1, 1}))),
	"access":                having(extension("1.3.6.1.5.5.7.1.1", false, []byte{1, 2})),
	"access method":         having(extension("1.3.6.1.5.5.7.1.1", false, tlv(0x30, tlv(0x30, []byte{5, 0})))),
	"critical access":       having(extension("1.3.6.1.5.5.7.1.1", true, tlv(0x30))),
	"revocation":            having(extension("2.5.29.31", false, []byte{1, 2})),
	"revocation point":      having(extension("2.5.29.31", false, tlv(0x30, tlv(0x30, []byte{0xA0, 2, 5, 0})))),
	"empty limits":          having(extension("2.5.29.30", true, tlv(0x30))),
	"text after limits":     having(extension("2.5.29.30", true, tlv(0x30, tlv(0xA0, tlv(0x30, called(host, "a")))), []byte{5, 0})),
	"limit of a host":       having(limits(called(host, "a..b"), nil)),
	"limit of an email":     having(limits(called(email, "a@b@c"), nil)),
	"limit of a mail host":  having(limits(called(email, "a..b"), nil)),
	"limit of a URI":        having(limits(called(uri, "10.0.0.1"), nil)),
	"limit of 3 bytes":      having(limits(nil, called(ip, "abc"))),
	"limit's mask":          having(limits(nil, called(ip, "\x0a\x00\x00\x00\xff\x00\xff\x00"))),
	"limit's mask, inside":  having(limits(nil, called(ip, "\x0a\x00\x00\x00\xff\xa0\x00\x00"))),
	"mapped limit":          having(limits(nil, called(ip, strings.Repeat("\x00", 10)+"\xff\xff\x0a\x00\x00\x01"+strings.Repeat("\xff", 16)))),
	"unknown limit":         having(limits(nil, called(0xA4, "\x30\x00"))),
	"PrintableString":       subject(0x13, "a@b"),
	"UTF8String":            subject(0x0C, "\xff"),
	"IA5String":             subject(0x16, "\xff"),
	"NumericString":         subject(0x12, "a"),
	"BMPString":             subject(0x1E, "\xd8\x00"),
	"odd BMPString":         subject(0x1E, "a"),
	"boolean in a name":     subject(1, "a"),
	"number in a name":      subject(2, "\x00\x01"),
	"bits in a name":        subject(3, "\x09"),
	"ID in a name":          subject(6, "\x80"),
	"date in a name":        subject(0x17, "x"),
	"name":                  func(f *forged) { f.subject = tlv(0x30, []byte{5, 0}) },
	"curve":                 key(ecID, tlv(6, []byte{0x2A}), "\x04"+strings.Repeat("a", 64)),
	"point":                 key(ecID, p256ID, "\x04"+strings.Repeat("a", 63)),
	"form of a point":       key(ecID, tlv(6, []byte{0x2B, 0x81, 4, 0, 0x23}), "\x05"+strings.Repeat("a", 132)),
	"point off the curve":   key(ecID, p256ID, "\x04"+strings.Repeat("a", 64)),
	"point off P-384":       key(ecID, tlv(6, []byte{0x2B, 0x81, 4, 0, 0x22}), "\x04"+strings.Repeat("a", 96)),
	"key of odd bits": func(f *forged) {
		f.spki = tlv(0x30, tlv(0x30, tlv(6, ecID), p256ID), tlv(3, []byte{1}, []byte("\x04"+strings.Repeat("a", 63)+"b")))
	},
	"compressed point":   key(ecID, p256ID, "\x02"+strings.Repeat("a", 32)),
	"RSA without NULL":   key(rsaID, nil, string(tlv(0x30, tlv(2, bytes.Repeat([]byte{1}, 256)), tlv(2, []byte{3})))),
	"RSA modulus":        key(rsaID, []byte{5, 0}, string(tlv(0x30, tlv(2, bytes.Repeat([]byte{0xF1}, 256)), tlv(2, []byte{3})))),
	"RSA exponent":       key(rsaID, []byte{5, 0}, string(tlv(0x30, tlv(2, bytes.Repeat([]byte{1}, 256)), tlv(2, []byte{0})))),
	"short Ed25519":      key([]byte{0x2B, 0x65, 0x70}, nil, "a"),
	"Ed25519 parameters": key([]byte{0x2B, 0x65, 0x70}, []byte{5, 0}, strings.Repeat("a", 32)),
}

var (
	ecID   = []byte{0x2A, 0x86, 0x48, 0xCE, 0x3D, 2, 1}
	p256ID = tlv(6, []byte{0x2A, 0x86, 0x48, 0xCE, 0x3D, 3, 1, 7})
	rsaID  = []byte{0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 1, 1, 1}
)

// having adds extensions, in place of those of the same kind.
func having(exts ...pkix.Extension) func(*forged) {
	return func(f *forged) {
		f.exts = slices.DeleteFunc(slices.Clone(f.exts), func(e pkix.Extension) bool { return e.Id.Equal(exts[0].Id) })
		f.exts = append(f.exts, exts...)
	}
}

func without(id string) func(*forged) {
	return func(f *forged) {
		f.exts = slices.DeleteFunc(slices.Clone(f.exts), func(e pkix.Extension) bool { return e.Id.String() == id })
	}
}

// subject adds a part with this value to the name.
func subject(tag byte, value string) func(*forged) {
	return func(f *forged) {
		f.subject = tlv(0x30, tlv(0x31, tlv(0x30, []byte{6, 3, 0x55, 4, 3}, tlv(tag, []byte(value)))))
	}
}

func key(id, parameters []byte, bits string) func(*forged) {
	return func(f *forged) {
		f.spki = tlv(0x30, tlv(0x30, tlv(6, id), parameters), tlv(3, []byte{0}, []byte(bits)))
	}
}

var criticalPolicy = extension("2.5.29.32", true, tlv(0x30, tlv(0x30, []byte{6, 1, 0x2A})))

// unknownToRustls is what Go accepts and rustls refuses without looking at it.
var unknownToRustls = map[string]func(*forged){
	"a critical policy":          having(criticalPolicy),
	"a critical policy mapping":  having(extension("2.5.29.33", true, tlv(0x30, tlv(0x30, []byte{6, 1, 0x2A}, []byte{6, 1, 0x2B})))),
	"no more policy mapping":     having(extension("2.5.29.36", true, tlv(0x30, []byte{0x81, 1, 0}))),
	"no more of any policy":      having(extension("2.5.29.54", true, []byte{2, 1, 0})),
	"any purpose, and no other":  having(purposes("2.5.29.37.0")),
	"a limit of directory names": having(extension("2.5.29.30", false, tlv(0x30, tlv(0xA0, tlv(0x30, called(0xA4, "\x30\x00")))))),
	"no such directory names":    having(extension("2.5.29.30", false, tlv(0x30, tlv(0xA1, tlv(0x30, called(0xA4, "\x30\x00")))))),
}

// issuerFlaws keep a certificate from signing others.
var issuerFlaws = map[string]func(*forged){
	"not a CA":             having(basic(false, -1)),
	"no basic constraints": without("2.5.29.19"),
	"no signing":           having(usage(0x80)),
	"only a late usage":    having(extension("2.5.29.15", true, []byte{3, 3, 7, 0, 0x80})),
	"another key": func(f *forged) {
		f.key = newKey()
		if f.issuer == f.name {
			f.by = f.key
		}
	},
}

// TestParityFlaws has a chain of a trusted certificate, an intermediate and the
// server's with one flaw at a time. No build may send the token.
func TestParityFlaws(t *testing.T) {
	t.Parallel()
	builds(t)
	check := func(name string, spoil func(root, middle, server *forged)) {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			root := authorityOf("root", nil)
			middle := authorityOf("middle", root)
			server := serverOf(middle)
			// Signed by the keys from before, whatever the flaw does.
			spoil(root, middle, server)
			golang, rust, say := accepted(t, [][]byte{root.der()}, server.key, server.der(), middle.der())
			if golang || rust {
				t.Errorf("accepted by Go: %v, by Rust: %v\n%s", golang, rust, say)
			}
		})
	}
	for name, spoil := range flaws {
		// A trusted certificate's own signature means nothing.
		if name != "wrong signature" {
			check("trusted "+name, func(root, _, _ *forged) {
				spoil(root)
				root.by = root.key
			})
		}
		check("intermediate "+name, func(_, middle, _ *forged) { spoil(middle) })
		check("server "+name, func(_, _, server *forged) { spoil(server) })
	}
	for name, spoil := range issuerFlaws {
		check("trusted "+name, func(root, _, _ *forged) { spoil(root) })
		check("intermediate "+name, func(_, middle, _ *forged) { spoil(middle) })
	}
	// rustls would find most of these too, but it is not asked about a server
	// that is a CA.
	either := func(name string, spoil func(root, middle, server *forged)) {
		check(name, spoil)
		check(name+", and the server is a CA", func(root, middle, server *forged) {
			*server = *authorityOf("server", middle, alternatives())
			spoil(root, middle, server)
		})
	}
	either("intermediate of version 1", func(_, middle, _ *forged) { middle.version, middle.exts = 1, nil })
	either("trusted, for no intermediate", func(root, _, _ *forged) { having(basic(true, 0))(root) })
	for name, limit := range map[string]pkix.Extension{
		"another address":   limits(called(ip, "\x0a\x00\x00\x00\xff\x00\x00\x00"), nil),
		"not this address":  limits(nil, called(ip, "\x7f\x00\x00\x00\xff\x00\x00\x00")),
		"an IPv6 address":   limits(called(ip, strings.Repeat("\x00", 32)), nil),
		"another host":      limits(called(host, "b.example"), nil),
		"not this host":     limits(nil, called(host, "a.example")),
		"another email":     limits(called(email, "you@a.example"), nil),
		"not this email":    limits(nil, called(email, "me@A.example")),
		"another mail host": limits(called(email, "b.example"), nil),
		"another URI":       limits(called(uri, "b.example"), nil),
		"not this URI":      limits(nil, called(uri, ".a.example")),
		"a wildcard":        limits(nil, called(host, "y.w.example")),
	} {
		either("trusted, for "+name, func(root, _, server *forged) {
			having(limit)(root)
			having(alternatives(called(host, "x.a.example"), called(host, "*.w.example"), called(email, "me@a.example"), called(uri, "https://x.a.example:1/")))(server)
		})
	}
	for limit, name := range map[string]string{".a.example": "a.example", "a.example": "xa.example"} {
		either("trusted, for "+limit+" and not "+name, func(root, _, server *forged) {
			having(limits(called(host, limit), nil))(root)
			having(alternatives(called(host, name)))(server)
		})
	}
	for name, odd := range map[string][]byte{
		"a URI without a host": called(uri, "urn:x"), "a URI of an address": called(uri, "https://10.0.0.1/"), "a URI of an IPv6 address": called(uri, "https://[::1]:1/"),
		"a broken email": called(email, "a..b@c"), "a broken host": called(host, "a..b"), "a host with a blank": called(host, "a b"),
	} {
		either("limits and "+name, func(root, _, server *forged) {
			having(limits(nil, called(host, "b.example")))(root)
			having(alternatives(odd))(server)
		})
	}

	// Go gives up after 100 certificates that could have signed another.
	t.Run("many of the same name", func(t *testing.T) {
		root := authorityOf("root", nil)
		server := serverOf(root)
		var store [][]byte
		for range 101 {
			store = append(store, authorityOf("root", nil).der())
		}
		for n, good := range map[int]bool{99: true, 100: false, 101: false} {
			golang, rust, say := accepted(t, append(slices.Clone(store[:n]), root.der()), server.key, server.der())
			if golang != good || rust != good {
				t.Errorf("after %d: accepted by Go: %v, by Rust: %v\n%s", n, golang, rust, say)
			}
		}
	})

	// A certificate that no chain needs.
	t.Run("one more", func(t *testing.T) {
		root := authorityOf("root", nil)
		server := serverOf(root)
		for name, spoil := range flaws {
			t.Run(name, func(t *testing.T) {
				t.Parallel()
				more := authorityOf("more", root)
				spoil(more)
				golang, rust, say := accepted(t, [][]byte{root.der()}, server.key, server.der(), more.der())
				if golang != rust {
					t.Errorf("accepted by Go: %v, by Rust: %v\n%s", golang, rust, say)
				}
			})
		}
	})

	// A CA as the server's certificate, for which rustls is not asked.
	for name, spoil := range issuerFlaws {
		check("a CA under a trusted one, "+name, func(root, middle, server *forged) {
			spoil(root)
			*middle = *authorityOf("unused", nil)
			*server = *authorityOf("server", root, alternatives())
			server.by = root.key
			if name == "another key" {
				server.by = newKey()
			}
		})
	}
	for name, spoil := range flaws {
		if name == "wrong signature" {
			continue
		}
		check("a CA under a trusted one, "+name, func(root, middle, server *forged) {
			spoil(root)
			root.by = root.key
			*middle = *authorityOf("unused", nil)
			*server = *authorityOf("server", root, alternatives())
		})
	}
	check("a CA under an intermediate, limited", func(root, middle, server *forged) {
		having(basic(true, 0))(root)
		*server = *authorityOf("server", middle, alternatives())
	})
	check("a CA with a wrong signature", func(_, middle, server *forged) {
		*server = *authorityOf("server", middle, alternatives())
		server.spoiled = true
	})
	// A chain in which a policy is required, and none is given.
	check("intermediate, a policy is required", func(_, middle, _ *forged) {
		having(extension("2.5.29.36", false, tlv(0x30, []byte{0x80, 1, 0})))(middle)
	})
	check("intermediate, any policy is mapped", func(_, middle, _ *forged) {
		any, one := []byte{6, 4, 0x55, 0x1D, 0x20, 0}, []byte{6, 1, 0x2A}
		middle.exts = append(middle.exts, extension("2.5.29.32", false, tlv(0x30, tlv(0x30, any))), extension("2.5.29.33", false, tlv(0x30, tlv(0x30, any, one))))
	})
	// The key of a server in the store signs the certificate of another.
	check("trusted server signs", func(root, middle, server *forged) {
		*root = *serverOf(root)
		root.issuer, root.by = root.name, root.key
		*middle = *authorityOf("unused", nil)
		*server = *serverOf(root)
		server.name = "other"
	})
}

// TestParityChains has chains that are good, which both builds must accept.
func TestParityChains(t *testing.T) {
	t.Parallel()
	builds(t)
	check := func(name string, key *ecdsa.PrivateKey, store [][]byte, chain ...[]byte) {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			golang, rust, say := accepted(t, store, key, chain...)
			if !golang || !rust {
				t.Errorf("accepted by Go: %v, by Rust: %v\n%s", golang, rust, say)
			}
		})
	}
	root := authorityOf("root", nil)
	one := authorityOf("one", root)
	two := authorityOf("two", one)
	server := serverOf(root)
	check("signed by a trusted CA", server.key, [][]byte{root.der()}, server.der())
	server = serverOf(one)
	check("one intermediate", server.key, [][]byte{root.der()}, server.der(), one.der())
	check("the trusted CA sent too", server.key, [][]byte{root.der()}, server.der(), one.der(), root.der())
	check("a trusted intermediate", server.key, [][]byte{one.der()}, server.der())
	server = serverOf(two)
	check("two intermediates", server.key, [][]byte{root.der()}, server.der(), one.der(), two.der())

	// The other trusted CA of the same name has expired, or has another key.
	expired, stranger := *root, authorityOf("root", nil)
	expired.from, expired.to = -2*time.Hour, -time.Hour
	check("one good trusted CA of three", server.key, [][]byte{expired.der(), stranger.der(), root.der()}, server.der(), two.der(), one.der())
	negative := *stranger
	negative.serial = -1
	check("one that cannot be read in the store", server.key, [][]byte{negative.der(), root.der()}, server.der(), two.der(), one.der())

	// "one" also has a certificate of another root.
	other := authorityOf("other", nil)
	crossed := *one
	crossed.issuer, crossed.by = other.name, other.key
	for name, store := range map[string]*forged{"the first": root, "the second": other} {
		check("cross-signed, trusting "+name, server.key, [][]byte{store.der()}, server.der(), two.der(), one.der(), crossed.der())
	}
	dead := crossed
	dead.from, dead.to = -2*time.Hour, -time.Hour
	check("cross-signed, one has expired", server.key, [][]byte{root.der(), other.der()}, server.der(), two.der(), dead.der(), one.der())

	own := serverOf(root)
	own.issuer, own.by = own.name, own.key
	itself := func(name string, f *forged) {
		der := f.der()
		check(name, f.key, [][]byte{der}, der)
	}
	itself("signed by itself and trusted", own)
	itself("trusted, but not its issuer", serverOf(root))
	itself("a CA signed by itself and trusted", authorityOf("server", nil, alternatives()))
	ca := authorityOf("server", two, alternatives())
	check("a CA under a trusted one", ca.key, [][]byte{two.der()}, ca.der())
	check("a CA under two intermediates", ca.key, [][]byte{root.der()}, ca.der(), two.der(), one.der())

	same := authorityOf("server", nil)
	ca = authorityOf("server", same, alternatives())
	ca.key = same.key
	check("a CA of its issuer's name and key, with other names", ca.key, [][]byte{same.der()}, ca.der())

	old := authorityOf("root", nil)
	old.version, old.exts = 1, nil
	server = serverOf(old)
	check("a trusted certificate of version 1", server.key, [][]byte{old.der()}, server.der())
	for name, change := range map[string]func(*forged){
		"no key usage":       without("2.5.29.15"),
		"an empty key usage": having(usage()),
		"any purpose":        having(purposes(forClients, "2.5.29.37.0")),
		"for servers":        having(purposes(forClients, forServers)),
		"no purpose":         having(purposes()),
		"length 1":           having(basic(true, 1)),
		"an odd extension":   having(extension("1.2.3.4", false, []byte{5, 0})),
		"key IDs that differ": func(f *forged) {
			having(extension("2.5.29.14", false, []byte{4, 1, 1}))(f)
			having(extension("2.5.29.35", false, tlv(0x30, []byte{0x80, 1, 2})))(f)
		},
		"a policy":          having(extension("2.5.29.32", false, tlv(0x30, tlv(0x30, []byte{6, 1, 0x2A})))),
		"a required policy": having(extension("2.5.29.36", false, tlv(0x30, []byte{0x80, 1, 0}))),
		"links": func(f *forged) {
			having(extension("1.3.6.1.5.5.7.1.1", false, tlv(0x30, tlv(0x30, []byte{6, 1, 0x2A}, called(uri, "http://a/")))))(f)
			having(extension("2.5.29.31", false, tlv(0x30, tlv(0x30, tlv(0xA0, tlv(0xA0, called(uri, "http://a/")))))))(f)
		},
		"a long name":      subjectOf(strings.Repeat("root", 60)),
		"these addresses":  having(limits(called(ip, "\x7f\x00\x00\x01\xff\x00\x00\x00"), nil)),
		"these hosts":      having(limits(called(host, "A.example"), nil)),
		"those below":      having(limits(called(host, ".example"), nil)),
		"not others":       having(limits(nil, slices.Concat(called(host, "b.example")))),
		"these emails":     having(limits(called(email, "me@A.example"), nil)),
		"these mail hosts": having(limits(called(email, ".example"), nil)),
		"these URIs":       having(limits(called(uri, "x.a.example"), nil)),
		"any host":         having(limits(called(host, ""), nil)),
	} {
		root := authorityOf("root", nil)
		change(root)
		middle := authorityOf("middle", root)
		names := alternatives(called(host, "x.a.example"), called(email, "me@a.example"), called(uri, "https://x.a.example:1/"))
		server := serverOf(middle, names)
		check("trusted with "+name, server.key, [][]byte{root.der()}, server.der(), middle.der())
		ca := authorityOf("server", middle, names)
		check("a CA under trusted with "+name, ca.key, [][]byte{root.der()}, ca.der(), middle.der())
	}

	// What rustls refuses without looking at it, wherever it is.
	for name, change := range unknownToRustls {
		for where := range 3 {
			chain := []*forged{authorityOf("root", nil), nil, nil}
			for i := range chain {
				switch i {
				case 1:
					chain[i] = authorityOf("middle", chain[0])
				case 2:
					chain[i] = serverOf(chain[1])
				}
				if i == where {
					change(chain[i])
				}
			}
			check(fmt.Sprintf("%s in %s", name, chain[where].name), chain[2].key, [][]byte{chain[0].der()}, chain[2].der(), chain[1].der())
		}
	}

	// The certificates of this system besides the good one.
	for _, file := range []string{"/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt", "/etc/ssl/ca-bundle.pem", "/etc/ssl/cert.pem"} {
		text, err := os.ReadFile(file)
		if err != nil {
			continue
		}
		var store [][]byte
		for block, rest := pem.Decode(text); block != nil; block, rest = pem.Decode(rest) {
			store = append(store, block.Bytes)
		}
		server := serverOf(two)
		check("the bundle "+file, server.key, append(store, root.der()), server.der(), two.der(), one.der())
	}
}

// subjectOf only renames: the certificates below keep the name of their issuer.
func subjectOf(name string) func(*forged) {
	return func(f *forged) { f.name, f.issuer = name, name }
}

// TestParityTrustPlaces puts the trusted certificate in a file, in a directory
// and behind a link there.
func TestParityTrustPlaces(t *testing.T) {
	t.Parallel()
	b := builds(t)
	root := authorityOf("root", nil)
	server := serverOf(root)
	listener, err := tls.Listen("tcp", "127.0.0.1:0", &tls.Config{Certificates: []tls.Certificate{{Certificate: [][]byte{server.der()}, PrivateKey: server.key}}, MinVersion: tls.VersionTLS12})
	if err != nil {
		t.Fatal(err)
	}
	srv := &http.Server{ErrorLog: log.New(io.Discard, "", 0), ReadHeaderTimeout: time.Minute, Handler: http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { _, _ = io.WriteString(w, "secure") })}
	go func() { _ = srv.Serve(listener) }()
	defer func() { _ = srv.Close() }()
	dir, away, empty := t.TempDir(), t.TempDir(), t.TempDir()
	text := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: root.der()})
	for _, file := range []string{filepath.Join(dir, "root.pem"), filepath.Join(empty, "none")} {
		if err := os.WriteFile(file, text, 0o600); err != nil {
			t.Fatal(err)
		}
	}
	links := filepath.Join(away, "links")
	if err := os.Mkdir(links, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(filepath.Join(dir, "root.pem"), filepath.Join(links, "0.pem")); err != nil {
		t.Skip(err)
	}
	none := filepath.Join(empty, "missing")
	for name, env := range map[string][2]string{
		"in the file": {filepath.Join(dir, "root.pem"), none}, "in a directory": {none, dir}, "in the second directory": {none, none + string(os.PathListSeparator) + dir},
		"behind a link": {none, links}, "nowhere": {none, none},
	} {
		t.Run(name, func(t *testing.T) {
			in := invocation{url: "https://" + listener.Addr().String(), env: []string{"SSL_CERT_FILE=" + env[0], "SSL_CERT_DIR=" + env[1]}, args: []string{"api", "/x"}}
			want := runAt(t, b.golang, in)
			got := runAt(t, b.rust, in)
			if got.code != want.code || (want.code == 0) != (name != "nowhere") {
				t.Errorf("exit %d, want %d; stderr: %s", got.code, want.code, got.stderr)
			}
		})
	}
}

// TestParityTrustedProxy asks a proxy over TLS, which gets the token of a
// request to http, with a trusted certificate that has expired.
func TestParityTrustedProxy(t *testing.T) {
	t.Parallel()
	b := builds(t)
	for name, age := range map[string]time.Duration{"valid": time.Hour, "expired": -time.Hour} {
		t.Run(name, func(t *testing.T) {
			root := authorityOf("root", nil)
			root.from, root.to = -2*time.Hour, age
			server := serverOf(root)
			url, asked := secure(t, tls.Certificate{Certificate: [][]byte{server.der()}, PrivateKey: server.key}, 0)
			file := filepath.Join(t.TempDir(), "store.pem")
			if err := os.WriteFile(file, pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: root.der()}), 0o600); err != nil {
				t.Fatal(err)
			}
			in := invocation{url: "http://acme.invalid", env: []string{"HTTP_PROXY=" + url, "SSL_CERT_FILE=" + file, "SSL_CERT_DIR=" + t.TempDir()}, args: []string{"api", "/x"}}
			for _, bin := range []string{b.golang, b.rust} {
				asked.Store(0)
				o := runAt(t, bin, in)
				if good := age > 0; (o.code == 0) != good || (asked.Load() > 0) != good {
					t.Errorf("%s: exit %d, %d requests, stderr: %s", bin, o.code, asked.Load(), o.stderr)
				}
			}
		})
	}
}

// tunnelTo is a proxy that leads every host to address.
func tunnelTo(address string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodConnect {
			w.WriteHeader(http.StatusBadGateway)
			return
		}
		there, err := net.Dial("tcp", address)
		for range 5 { // A busy Windows runner refuses some.
			if err == nil {
				break
			}
			time.Sleep(200 * time.Millisecond)
			there, err = net.Dial("tcp", address)
		}
		if err != nil {
			w.WriteHeader(http.StatusBadGateway)
			return
		}
		defer there.Close()
		w.WriteHeader(http.StatusOK)
		here, buffered, err := http.NewResponseController(w).Hijack()
		if err != nil {
			return
		}
		defer here.Close()
		go func() { _, _ = io.Copy(there, buffered) }()
		_, _ = io.Copy(here, there)
	}
}

// TestParityHostNames asks for hosts of many names, through a proxy that leads
// all of them to a server here, whose certificate has other names.
func TestParityHostNames(t *testing.T) {
	t.Parallel()
	b := builds(t)
	root := authorityOf("root", nil)
	file := filepath.Join(t.TempDir(), "store.pem")
	if err := os.WriteFile(file, pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: root.der()}), 0o600); err != nil {
		t.Fatal(err)
	}
	hosts := []string{"a.example", "A.Example", "a.example.", "b.a.example", "corp", "corp.", "a.corp", "xn--bcher-kva.corp", "10.0.0.1", "[fd00::1]", "[::ffff:10.0.0.1]"}
	var good, bad atomic.Int64
	t.Run("all", func(t *testing.T) {
		for i, names := range [][]string{
			{"a.example"},
			{"A.EXAMPLE"},
			{"a.example."},
			{"*.example"},
			{"*.a.example", "corp"},
			{"*"},
			{"*."},
			{"."},
			{""},
			{"*.corp"},
			{"*.CORP", "b.example"},
			{"a*.corp"},
			{"*a.corp"},
			{"a.*"},
			{"*.*"},
			{"*.*.example"},
			{"b.*.example"},
			{"my_host.corp"},
			{"*.a.example."},
			{"a..example"},
			{"-a.corp"},
			{"a.example", "a.corp", "*.xn--p1ai"},
			{"ip:\x0a\x00\x00\x01"},
			{"10.0.0.1"},
			{"ip:\xfd" + strings.Repeat("\x00", 14) + "\x01", "a.corp"},
			{},
		} {
			for _, plain := range []bool{true, false} {
				if !plain && i%3 != 0 {
					continue
				}
				var list []byte
				for _, n := range names {
					if address, is := strings.CutPrefix(n, "ip:"); is {
						list = append(list, called(ip, address)...)
					} else {
						list = append(list, called(host, n)...)
					}
				}
				server := serverOf(root, purposes(forServers))
				if len(names) > 0 {
					server = serverOf(root, purposes(forServers), extension("2.5.29.17", false, tlv(0x30, list)))
				}
				if !plain {
					server = serverOf(root, append(server.exts, criticalPolicy)...)
				}
				front := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { _, _ = io.WriteString(w, "secure") }))
				front.Config.ErrorLog = log.New(io.Discard, "", 0)
				front.TLS = &tls.Config{Certificates: []tls.Certificate{{Certificate: [][]byte{server.der()}, PrivateKey: server.key}}, MinVersion: tls.VersionTLS12}
				if len(names)%2 == 0 {
					front.TLS.MaxVersion = tls.VersionTLS12
				}
				front.StartTLS()
				t.Cleanup(front.Close)
				proxy := httptest.NewServer(tunnelTo(front.Listener.Addr().String()))
				t.Cleanup(proxy.Close)
				for _, h := range hosts {
					// rustls drops the last dot, so ytrack does not see that these are the same.
					if slices.Contains(names, h) && strings.HasSuffix(h, ".") {
						continue
					}
					t.Run(fmt.Sprintf("%s with %q %v", h, names, plain), func(t *testing.T) {
						t.Parallel()
						in := invocation{url: "https://" + h, env: []string{"SSL_CERT_FILE=" + file, "SSL_CERT_DIR=" + t.TempDir(), "HTTPS_PROXY=" + proxy.URL}, args: []string{"api", "/x"}}
						want, got := runAt(t, b.golang, in), runAt(t, b.rust, in)
						if want.code == 0 {
							good.Add(1)
						} else {
							bad.Add(1)
						}
						// rustls leaves out the last dot of a name.
						for _, o := range []*outcome{&got, &want} {
							o.stderr = strings.TrimSuffix(strings.TrimSpace(o.stderr), ".")
						}
						compare(t, got, want)
					})
				}
			}
		}
	})
	t.Logf("%d accepted, %d refused", good.Load(), bad.Load())
	if good.Load() == 0 || bad.Load() == 0 {
		t.Error("the cases are all of one kind")
	}
}

// TestParityRandomChains makes chains with random flaws in random places, and
// stores with some of their certificates. PARITY_CHAINS says how many, and
// PARITY_SEED repeats a run.
func TestParityRandomChains(t *testing.T) {
	t.Parallel()
	builds(t)
	number := func(name string, or int) int {
		if n, err := strconv.Atoi(os.Getenv(name)); err == nil {
			return n
		}
		return or
	}
	count, seed := number("PARITY_CHAINS", few(150)), number("PARITY_SEED", int(time.Now().UnixNano()%1e9))
	t.Logf("PARITY_SEED=%d", seed)
	var good, bad atomic.Int64
	t.Run("all", func(t *testing.T) {
		gate := make(chan struct{}, 12)
		for i := range count {
			t.Run(strconv.Itoa(i), func(t *testing.T) {
				t.Parallel()
				gate <- struct{}{}
				defer func() { <-gate }()
				store, key, chain, story := randomChain(mathrand.New(mathrand.NewPCG(uint64(seed), uint64(i)))) // Repeatable on purpose.
				golang, rust, say := accepted(t, store, key, chain...)
				if golang {
					good.Add(1)
				} else {
					bad.Add(1)
				}
				// rustls refuses the first where Go does not, and is free to
				// refuse what a changed bit makes.
				strict := slices.ContainsFunc(story, func(s string) bool {
					return strings.Contains(s, ": version 2") || strings.Contains(s, ": garbled")
				})
				if rust && !golang || golang && !rust && !strict {
					t.Errorf("accepted by Go: %v, by Rust: %v\n%s\n%s", golang, rust, strings.Join(story, "\n"), say)
				}
			})
		}
	})
	t.Logf("%d accepted, %d refused", good.Load(), bad.Load())
	if good.Load() == 0 || bad.Load() == 0 {
		t.Error("the cases are all of one kind")
	}
}

func randomChain(r *mathrand.Rand) (store [][]byte, own *ecdsa.PrivateKey, chain [][]byte, story []string) {
	one := func(n int) bool { return r.IntN(n) == 0 }
	pick := func(from map[string]func(*forged)) (string, func(*forged)) {
		names := make([]string, 0, len(from))
		for name := range from {
			names = append(names, name)
		}
		slices.Sort(names)
		name := names[r.IntN(len(names))]
		return name, from[name]
	}
	// Changes that may or may not matter, by where they are.
	quirks := map[string]func(*forged){
		"length 0": having(basic(true, 0)), "length 1": having(basic(true, 1)), "length 2": having(basic(true, 2)),
		"any purpose": having(purposes("2.5.29.37.0")), "servers": having(purposes(forServers)), "no usage": having(usage()), "no usage at all": without("2.5.29.15"),
		"loopback only": having(limits(called(ip, "\x7f\x00\x00\x00\xff\x00\x00\x00"), nil)), "not loopback": having(limits(nil, called(ip, "\x7f\x00\x00\x00\xff\x00\x00\x00"))),
		"example only": having(limits(called(host, "example"), nil)), "not a.example": having(limits(nil, called(host, "a.example"))),
		"names": having(alternatives(called(host, "a.example"))), "a wildcard": having(alternatives(called(host, "*.example"))),
		"version 1": func(f *forged) { f.version = 1; f.exts = nil }, "version 2": func(f *forged) { f.version = 2; f.exts = nil },
		"key ID": having(extension("2.5.29.14", false, []byte{4, 1, 1})), "issuer's key ID": having(extension("2.5.29.35", false, tlv(0x30, []byte{0x80, 1, 1}))),
	}
	maps.Copy(quirks, unknownToRustls)
	for name, l := range map[string][]byte{"mails": called(email, "a.example"), "URIs": called(uri, ".example"), "mail": called(email, "me@a.example")} {
		quirks["only these "+name] = having(limits(l, nil))
		quirks["not these "+name] = having(limits(nil, l))
	}
	quirks["other names"] = having(alternatives(called(email, "me@a.example"), called(uri, "https://b.example/")))
	spoil := func(where string, f *forged, odds int) {
		for _, kind := range []map[string]func(*forged){flaws, issuerFlaws, quirks} {
			if !one(odds) {
				continue
			}
			name, change := pick(kind)
			change(f)
			// Only its own signature can be made again with another key.
			if f.issuer == f.name {
				f.by = f.key
			}
			story = append(story, where+": "+name)
		}
	}
	garble := func(where string, f *forged) {
		if one(12) {
			f.garbled = [2]int{r.IntN(1 << 16), 1 << r.IntN(8)}
			story = append(story, fmt.Sprintf("%s: garbled %v", where, f.garbled))
		}
	}
	odds := 4 + r.IntN(30)
	roots := []*forged{authorityOf("root", nil)}
	if one(3) {
		// Another of the same name, with the same key or not.
		twin := authorityOf("root", nil)
		if one(2) {
			twin.key, twin.by = roots[0].key, roots[0].key
		}
		roots = append(roots, twin)
		story = append(story, "two roots")
	}
	var middles []*forged
	last := roots[r.IntN(len(roots))]
	for i := range r.IntN(4) {
		next := authorityOf("middle "+strconv.Itoa(i), last)
		middles = append(middles, next)
		if one(4) {
			// The same authority under another issuer.
			cross := *next
			from := roots[r.IntN(len(roots))]
			cross.issuer, cross.by, cross.exts = from.name, from.key, slices.Clone(next.exts)
			middles = append(middles, &cross)
			story = append(story, "cross-signed "+next.name)
		}
		last = next
	}
	server := serverOf(last)
	if one(4) {
		server = authorityOf("server", last, alternatives())
		story = append(story, "the server is a CA")
	}
	if one(8) {
		server.issuer, server.by = server.name, server.key
		story = append(story, "the server signed itself")
	}
	for i, f := range roots {
		spoil("root "+strconv.Itoa(i), f, odds)
		garble("root "+strconv.Itoa(i), f)
	}
	for i, f := range middles {
		spoil("middle "+strconv.Itoa(i), f, odds)
		garble("middle "+strconv.Itoa(i), f)
	}
	spoil("server", server, 2*odds)
	garble("server", server)
	leaf := server.der()
	chain = [][]byte{leaf}
	for i, f := range middles {
		der := f.der()
		switch r.IntN(12) {
		case 0:
			store = append(store, der)
			story = append(story, "trusted middle "+strconv.Itoa(i))
		case 1:
			store, chain = append(store, der), append(chain, der)
			story = append(story, "trusted and sent middle "+strconv.Itoa(i))
		case 2:
			if one(3) {
				story = append(story, "missing middle "+strconv.Itoa(i))
				continue
			}
			chain = append(chain, der)
		default:
			chain = append(chain, der)
		}
	}
	for i, f := range roots {
		der := f.der()
		if one(8) {
			story = append(story, "not trusted root "+strconv.Itoa(i))
		} else {
			store = append(store, der)
		}
		if one(6) {
			chain = append(chain, der)
			story = append(story, "sent root "+strconv.Itoa(i))
		}
	}
	if one(6) {
		store = append(store, leaf)
		story = append(story, "trusted server")
	}
	r.Shuffle(len(store), func(i, j int) { store[i], store[j] = store[j], store[i] })
	r.Shuffle(len(chain)-1, func(i, j int) { chain[i+1], chain[j+1] = chain[j+1], chain[i+1] })
	return store, server.key, chain, story
}
