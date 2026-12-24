package parity

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math/rand/v2"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
)

// answer replaces the fake's answer to a method and a path suffix.
type answer struct {
	method, path string
	status       int
	body         string
}

// workServer is a fake with the sample data whose answers can be replaced. It
// records every request.
func workServer(t *testing.T, maxTop int, instead ...answer) (string, *recorder) {
	t.Helper()
	yt := cmdtest.NewFakeYouTrack(t, "")
	yt.Token = fakeToken
	yt.SeedSampleIssues()
	yt.SeedSampleProjects()
	yt.SeedSampleWorkItems()
	yt.SeedSampleHistory()
	yt.MaxTop = maxTop
	rec := &recorder{}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		r.Body = io.NopCloser(bytes.NewReader(body))
		rec.add(fmt.Sprintf("%s %s?%s %s", r.Method, r.URL.EscapedPath(), r.URL.RawQuery, body))
		for _, a := range instead {
			if r.Method == a.method && strings.HasSuffix(r.URL.Path, a.path) {
				if skip := r.URL.Query().Get("$skip"); skip != "" && skip != "0" && a.status == http.StatusOK {
					_, _ = io.WriteString(w, "[]")
					return
				}
				w.WriteHeader(a.status)
				_, _ = io.WriteString(w, a.body)
				return
			}
		}
		yt.Server.Config.Handler.ServeHTTP(w, r)
	}))
	t.Cleanup(srv.Close)
	return srv.URL, rec
}

// onWork runs both builds, each with a server of its own, and compares them.
func onWork(t *testing.T, name string, maxTop int, args []string, instead ...answer) {
	t.Helper()
	b := builds(t)
	t.Run(name, func(t *testing.T) {
		t.Parallel()
		var got [2]outcome
		for i, bin := range []string{b.rust, b.golang} {
			url, rec := workServer(t, maxTop, instead...)
			got[i] = runAt(t, bin, invocation{url: url, args: args})
			got[i].requests = rec.take()
			got[i].stderr = strings.ReplaceAll(got[i].stderr, strings.TrimPrefix(url, "http://"), "HOST")
		}
		compare(t, got[0], got[1])
	})
}

// TestParityWorkNotFound compares messages that name the host.
func TestParityWorkNotFound(t *testing.T) {
	for _, args := range [][]string{
		{"work-item", "list", "NOPE-1"},
		{"work-item", "list", "https://a.example/issue/NSR-40"},
		{"work-item", "add", "NOPE-1", "-d", "1h", "--date", "2026-10-07"},
		{"work-item", "add", "NOPE-1", "-d", "1h", "--date", "2026-10-07", "--type", "Testing"},
		{"work-item", "add", "https://other.example/issue/NSR-40", "-d", "1h", "--date", "x"},
		{"work-item", "edit", "NSR-40", "115-99", "--duration", "1h"},
		{"work-item", "edit", "NOPE-1", "115-1", "--duration", "1h"},
		{"work-item", "delete", "NSR-40", "115-99", "--yes"},
		{"work-item", "delete", "NOPE-1", "115-1", "--yes"},
	} {
		onWork(t, strings.Join(args, " "), 0, args)
	}
}

const itemsPath = "/api/issues/NSR-40/timeTracking/workItems"

// workRequests are commands with each request they send.
var workRequests = []struct {
	args  string
	sends []answer
}{
	{"work-item list NSR-40 -a me", []answer{{method: "GET", path: "/api/users/me"}, {method: "GET", path: itemsPath}}},
	{"work-item add NSR-40 -d 1h --date 2026-10-07 --type Testing", []answer{
		{method: "GET", path: "/api/issues/NSR-40"}, {method: "GET", path: "/timeTrackingSettings"}, {method: "POST", path: itemsPath},
	}},
	{"work-item edit NSR-40 115-1 -d 1h --type Testing", []answer{
		{method: "GET", path: "/api/issues/NSR-40"}, {method: "GET", path: "/115-1"}, {method: "GET", path: "/timeTrackingSettings"}, {method: "POST", path: "/115-1"},
	}},
	{"work-item delete NSR-40 115-1 --yes", []answer{{method: "GET", path: "/api/issues/NSR-40"}, {method: "GET", path: "/115-1"}, {method: "DELETE", path: "/115-1"}}},
	{"work-item report", []answer{{method: "GET", path: "/api/users/me"}, {method: "GET", path: "/api/workItems"}}},
	{"tag list", []answer{{method: "GET", path: "/api/tags"}}},
	{"tag create new", []answer{{method: "GET", path: "/api/tags"}, {method: "POST", path: "/api/tags"}}},
	{"query list", []answer{{method: "GET", path: "/api/savedQueries"}}},
}

// TestParityWorkFailures lets each request of each command fail in turn.
func TestParityWorkFailures(t *testing.T) {
	for _, c := range workRequests {
		for _, at := range c.sends {
			for _, how := range []answer{
				{status: 401, body: `{"error":"Unauthorized","error_description":"Bad token"}`},
				{status: 403, body: `{"error":"Forbidden"}`},
				{status: 404, body: `{"error":"Not Found","error_description":"Entity with id X not found"}`},
				{status: 400, body: "not JSON"},
				{status: 500, body: ""},
				{status: 200, body: ""},
				{status: 200, body: " \n"},
				{status: 200, body: "null"},
				{status: 200, body: "<html>"},
				{status: 200, body: `{"id": tru}`},
				{status: 200, body: `[{"id": "1"`},
				{status: 200, body: `[{"id": "1"},]`},
				{status: 200, body: "[1 2]"},
			} {
				how.method, how.path = at.method, at.path
				name := fmt.Sprintf("%s/%s %s/%d %s", c.args, at.method, strings.ReplaceAll(at.path, "/", "|"), how.status, how.body)
				onWork(t, name, 0, strings.Fields(c.args), how)
			}
		}
	}
}

// TestParityWorkAnswers compares answers the sample data does not have.
func TestParityWorkAnswers(t *testing.T) {
	const odd = `[{}, {"id":"1-1","date":null,"duration":null,"author":null,"type":null,"text":null,"issue":null},
{"id":"1-2","date":0,"duration":{},"author":{},"type":{},"text":"a\u001b[31mb\tc\nd \u2028 <&>","issue":{}},
{"id":"1-3","date":1791331199999,"duration":{"minutes":61,"presentation":""},"author":{"login":"jdoe","fullName":null},"type":{"name":"T"},"issue":{"idReadable":"NSR-41"}},
{"id":"1-4","date":253402214400000,"duration":{"minutes":60000,"presentation":"25w"},"author":{"login":"jroe"},"issue":{"idReadable":"A B/ü-1"}},
{"id":"1-5","date":-1,"duration":{"minutes":120},"author":{"login":"jroe"},"issue":{"idReadable":"NSR-40"}},
{"id":"1-6","date":1791331200000,"duration":{"minutes":61},"issue":{"idReadable":"NSR-39"}}] trailing`
	list := []answer{{method: "GET", path: itemsPath, status: 200, body: odd}, {method: "GET", path: "/api/workItems", status: 200, body: odd}}
	all := []string{"--json", "id,date,duration,author,type,text,issue,url"}
	for _, args := range [][]string{
		{"work-item", "list", "NSR-40"},
		append([]string{"work-item", "list", "NSR-40"}, all...),
		{"work-item", "list", "NSR-40", "--until", "2026-10-06"},
		{"work-item", "list", "NSR-40", "--since", "1970-01-01"},
		{"work-item", "list", "NSR-40", "-a", "jdoe"},
		{"work-item", "report"},
		{"work-item", "report", "--json", "issues,days,items,minutes,duration"},
	} {
		onWork(t, strings.Join(args, " "), 0, args, list...)
	}
	for _, body := range []string{"{}", `{"id":"9-9","date":0,"duration":{"minutes":5},"issue":{"idReadable":"NSR-41"}}`} {
		args := append([]string{"work-item", "add", "NSR-40", "-d", "1h", "--date", "2026-10-07"}, all...)
		onWork(t, "add "+body, 0, args, answer{"POST", itemsPath, 200, body})
		onWork(t, "delete "+body, 0, []string{"work-item", "delete", "NSR-40", "115-1", "--yes"}, answer{"GET", "/115-1", 200, body})
	}
	for name, body := range map[string]string{
		"off": `{"enabled":false,"workItemTypes":[{"id":"117-1","name":"Testing"}]}`, "unknown": "{}", "no types": `{"enabled":true}`,
		"a name that is another's ID": `{"enabled":true,"workItemTypes":[{"id":"117-1","name":"x"},{"id":"117-0","name":"117-1"}]}`,
		"names that differ in case":   `{"enabled":true,"workItemTypes":[{"id":"1","name":"TESTING"},{"id":"117-2","name":"testing"},{"id":"3","name":"Testing"}]}`,
		"no ID":                       `{"enabled":true,"workItemTypes":[{"name":"testing"}]}`,
	} {
		for _, kind := range []string{"117-1", "testing", "TESTING"} {
			args := []string{"work-item", "add", "NSR-40", "-d", "1h", "--date", "2026-10-07", "--type", kind}
			onWork(t, "type "+kind+" "+name, 0, args, answer{"GET", "/timeTrackingSettings", 200, body})
		}
	}
	noProject := answer{"GET", "/api/issues/NSR-40", 200, `{"idReadable":"NSR-40","project":{"id":"0-12"}}`}
	onWork(t, "a project without a short name", 0, strings.Fields("work-item add NSR-40 -d 1h --type Coding --date 2026-10-07"), noProject)
	for _, path := range []string{"/api/tags", "/api/savedQueries"} {
		command := map[string]string{"/api/tags": "tag list", "/api/savedQueries": "query list"}[path]
		for _, body := range []string{"[]", `[{}, {"id":"1","name":"a\tb","query":null,"owner":{}}, {"id":"2","name":"<x>","query":"#Unresolved","owner":{"login":"me"}}]`} {
			onWork(t, command+" "+body, 0, strings.Fields(command), answer{"GET", path, 200, body})
			onWork(t, command+" --json "+body, 0, append(strings.Fields(command), "--json", "id,name,owner"), answer{"GET", path, 200, body})
		}
	}
	onWork(t, "a tag that exists in another case", 0, []string{"tag", "create", "grÜn"}, answer{"GET", "/api/tags", 200, `[{"id":"6-9","name":"Grün \"x\""},{"id":"6-8","name":"GRün"}]`})
	for _, args := range []string{"work-item list NSR-40", "work-item report --json items", "tag list", "query list", "tag create x"} {
		for _, most := range []int{1, 2, 3} {
			onWork(t, fmt.Sprintf("%s in pages of %d", args, most), most, strings.Fields(args))
		}
	}
}

// echoServer answers a new work item with its request's body as the ID, which
// the command prints.
func echoServer(t *testing.T) string {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		_ = json.NewEncoder(w).Encode(map[string]any{"id": string(body)})
	}))
	t.Cleanup(srv.Close)
	return srv.URL
}

// sameInputs runs both builds on many inputs at once and compares them.
func sameInputs(t *testing.T, inputs []string, in func(input string) invocation) {
	t.Helper()
	b := builds(t)
	gate := make(chan struct{}, 2*runtime.GOMAXPROCS(0))
	accepted := make(chan bool, len(inputs))
	t.Run("all", func(t *testing.T) {
		for i, input := range inputs {
			t.Run(fmt.Sprint(i), func(t *testing.T) {
				t.Parallel()
				gate <- struct{}{}
				defer func() { <-gate }()
				got, want := runAt(t, b.rust, in(input)), runAt(t, b.golang, in(input))
				if got.code != want.code || got.stdout != want.stdout || got.stderr != want.stderr {
					t.Errorf("%q:\n%d %s%s\nwant:\n%d %s%s", input, got.code, got.stdout, got.stderr, want.code, want.stdout, want.stderr)
				}
				accepted <- want.code == 0
			})
		}
	})
	close(accepted)
	n := 0
	for ok := range accepted {
		if ok {
			n++
		}
	}
	// A generator that only makes good or only bad inputs proves little.
	if n < len(inputs)/20 || n > len(inputs)*19/20 {
		t.Errorf("%d of %d inputs were accepted", n, len(inputs))
	}
}

// TestParityWorkDurations compares how both builds read and word durations.
func TestParityWorkDurations(t *testing.T) {
	url := echoServer(t)
	r := rand.New(rand.NewPCG(1, 2)) // repeatable inputs
	numbers := []string{
		"0", "1", "2", "7", "15", "30", "45", "90", "007", "0.5", "1.5", "0.25", "1.1", "1.01", "2.75", ".5", "1.", "1.0", "0.05", "0.016666666666666666666666666666",
		"35791394", "35791395", "2147483647", "2147483648", "99999999999999999999", "0.0000000000000000000000000001", "2147483647.0000000000000000000000000001", "-1", "+1", "1e3", "1_0", "٣",
	}
	units := []string{
		"h", "h", "m", "m", "hr", "hrs", "hour", "hours", "min", "mins", "minute", "minutes", "H", "M", "Hours", "MİN", "d", "w", "day", "days", "weeks", "daylight", "s", "sec", "mo", "", "µ", "ſ", "\u212a",
	}
	blanks := []string{"", "", "", " ", " ", "  ", "\t", "\n", "\u00a0", "\v", "\f", ",", "\u0085"}
	inputs := []string{"", " ", "\u2003", "90", " 90 ", "\u00a090", "1h 30m", "30m 1h", "1hour", "h", "about 2h", "0.5m0.5m", "\x01", "\x7f", "\"", "\\", "é", "\u200b1h", "1h\ufeff"}
	for len(inputs) < 1500 {
		var b strings.Builder
		for range 1 + r.IntN(3) {
			b.WriteString(blanks[r.IntN(len(blanks))] + numbers[r.IntN(len(numbers))] + blanks[r.IntN(len(blanks))] + units[r.IntN(len(units))])
		}
		inputs = append(inputs, b.String())
	}
	sameInputs(t, inputs, func(s string) invocation {
		return invocation{url: url, args: []string{"work-item", "add", "NSR-40", "--date", "2026-10-07", "--duration=" + s}}
	})
}

// TestParityWorkDays compares how both builds read and word days.
func TestParityWorkDays(t *testing.T) {
	url := echoServer(t)
	r := rand.New(rand.NewPCG(3, 4)) // repeatable inputs
	inputs := []string{
		"2024-02-29", "2023-02-29", "2000-02-29", "2100-02-29", "1970-01-01", "1969-12-31", "9999-12-31", "9999-12-30", "0000-01-01", "10000-01-01", " 2026-10-07 ", "\u00a02026-10-07", "Auto", "AUTO", "auto ", "today",
		"2026-10-07T00:00", "2026/10/07", "2026-10-07-", "2026--10-07", "٢٠٢٦-10-07", "+2026-10-07", "2026-+1-07", "2026-10- 7", "2026-010-07",
	}
	for len(inputs) < 700 {
		year := []string{"2026", "1970", "1969", "9999", "26", "02026", "2024", "1999"}[r.IntN(8)]
		inputs = append(inputs, fmt.Sprintf([]string{"%s-%02d-%02d", "%s-%d-%d", "%s-%d-%02d", "%s-%03d-%d"}[r.IntN(4)], year, r.IntN(14), r.IntN(34)))
	}
	sameInputs(t, inputs, func(s string) invocation {
		return invocation{url: url, args: []string{"work-item", "add", "NSR-40", "-d", "1m", "--date=" + s}}
	})
}

// TestParityWorkToday compares the day --date auto sends. The clock is the
// real one, so it uses zones on both sides of UTC: at any time some of them
// are in another day.
func TestParityWorkToday(t *testing.T) {
	b, url := builds(t), echoServer(t)
	names := []string{"UTC", "Local", "", "Nope/Nope", "America", "zone.tab", "../Tokyo", "/usr/share/zoneinfo/Asia/Tokyo", `\x`, "EST5EDT", "EST5EDT4,M3.2.0,M11.1.0", ":", "etc/gmt+12", "pacific/kiritimati"}
	for h := -14; h <= 12; h++ {
		names = append(names, fmt.Sprintf("Etc/GMT%+d", h))
	}
	for _, z := range []string{"Etc/GMT+12", "Pacific/Kiritimati"} {
		names = append(names, ":"+z, " "+z+" ", "/usr/share/zoneinfo/"+z, z+"/")
	}
	days := map[string]bool{}
	check := func(name, config string, env ...string) {
		t.Run(name, func(t *testing.T) {
			dir := t.TempDir()
			if err := os.WriteFile(filepath.Join(dir, "config.yml"), []byte(config), 0o600); err != nil {
				t.Fatal(err)
			}
			for _, date := range [][]string{nil, {"--date", "auto"}, {"--date="}} {
				in := invocation{url: url, env: append([]string{"YTRACK_CONFIG_DIR=" + dir}, env...), args: append([]string{"work-item", "add", "NSR-40", "-d", "1m"}, date...)}
				hour := time.Now().Truncate(time.Hour)
				got, want := runAt(t, b.rust, in), runAt(t, b.golang, in)
				if !time.Now().Truncate(time.Hour).Equal(hour) {
					got, want = runAt(t, b.rust, in), runAt(t, b.golang, in)
				}
				compare(t, got, want)
				days[want.stdout] = true
			}
		})
	}
	for _, name := range names {
		check("TZ "+name, "", "TZ="+name)
		check("timezone "+name, fmt.Sprintf("timezone: %q\n", name), "TZ=Pacific/Kiritimati")
	}
	check("ZONEINFO", "timezone: Tokyo\n", "ZONEINFO=/usr/share/zoneinfo/Asia")
	if len(days) < 3 { // two days and an empty output
		t.Errorf("every zone is in the same day: %v", days)
	}
}

// TestParityLocalTime compares the zone jq and templates call local.
func TestParityLocalTime(t *testing.T) {
	b, url := builds(t), echoServer(t)
	for _, tz := range []string{"", ":", "UTC", "Europe/Berlin", ":Europe/Berlin", "/usr/share/zoneinfo/Asia/Tokyo", "europe/berlin", "Nope/Nope", "EST5EDT4,M3.2.0,M11.1.0", "../Tokyo"} {
		for _, output := range [][]string{
			{"--jq", `1782000000, 1767571200 | localtime, strflocaltime("%F %T %Z %z")`},
			{"--jq", `"2026-07-01 CEST" | strptime("%F %Z") | mktime`},
			{"--template", `{{timefmt "2006-01-02 15:04 MST" "2026-07-01T10:00:00Z"}}`},
		} {
			t.Run(tz+" "+output[1], func(t *testing.T) {
				in := invocation{url: url, env: []string{"TZ=" + tz}, args: append([]string{"api", "/x"}, output...)}
				compare(t, runAt(t, b.rust, in), runAt(t, b.golang, in))
			})
		}
	}
}

// seededEnv is a home with two hosts: only the second one has project NSR, or
// both do.
func seededEnv(t *testing.T, both bool, files map[string]string) authEnv {
	t.Helper()
	a, b := twoServers(t)
	for _, yt := range []*cmdtest.FakeYouTrack{a, b} {
		if yt == b || both {
			yt.SeedSampleIssues()
			yt.SeedSampleProjects()
			yt.SeedSampleWorkItems()
			yt.SeedSampleHistory()
		}
	}
	e := newAuthEnv(t, a, b, "unix:path=/nonexistent/bus")
	if err := os.MkdirAll(e.config(), 0o700); err != nil {
		t.Fatal(err)
	}
	for name, text := range files {
		text = strings.ReplaceAll(e.fill(text), "{TOKEN2}", b.Token)
		if err := os.WriteFile(filepath.Join(e.config(), name), []byte(text), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	return e
}

// onURL is s with its issue named by a URL on host.
func (s step) onURL(host string) step {
	s.args = append([]string{}, s.args...)
	s.args[2] = "http://" + host + "/issue/" + s.args[2] + "/slug?x=1#focus"
	return s
}

// TestParityWorkHosts compares which host each command uses, with two logged
// in, a folder rule and issue URLs. Every host is on loopback.
func TestParityWorkHosts(t *testing.T) {
	b := builds(t)
	const open = "default_host: \"{A}\"\nhosts:\n  \"{A}\": {url: \"http://{A}\", user: jdoe, storage: file}\n  \"{B}\": {url: \"http://{B}\", user: jroe, storage: file}\n"
	fenced := strings.Replace(open, "user: jroe", "user: jroe, paths: [\"~/work/**\"]", 1)
	const one = "default_host: \"{B}\"\nhosts:\n  \"{B}\": {url: \"http://{B}\", storage: file}\n"
	const tokens = "\"{A}\": \"{TOKEN}\"\n\"{B}\": \"{TOKEN2}\"\n"
	add := []string{"work-item", "add", "NSR-40", "-d", "1h", "--date", "2026-10-07"}
	steps := []step{
		ytrack("work-item", "list", "NSR-40"),
		ytrack("work-item", "list", "NSR-40", "-a", "me", "--json", "id,url"),
		ytrack("work-item", "list", "NOPE-1"),
		ytrack(add...),
		ytrack("work-item", "add", "NSR-40", "-d", "1h", "--date", "x"),
		ytrack("work-item", "add", "NSR-41", "-d", "1h", "--date", "2026-10-07", "--type", "Testing"),
		ytrack("work-item", "add", "NOPE-1", "-d", "1h", "--date", "2026-10-07"),
		ytrack("work-item", "add", "NSR-40", "-d", "1h", "--date", "2026-10-07", "--host", "{A}"),
		ytrack("work-item", "add", "NSR-40", "-d", "1h", "--date", "2026-10-07", "--host", "{B}"),
		ytrack("work-item", "edit", "NSR-40", "115-1", "-d", "5m"),
		ytrack("work-item", "edit", "NSR-40", "115-99", "-d", "5m"),
		ytrack("work-item", "edit", "NSR-40", "115-1", "--date", "x"),
		ytrack("work-item", "delete", "NSR-40", "115-2", "--yes"),
		ytrack("work-item", "delete", "NSR-40", "115-2", "--yes"),
		ytrack("work-item", "report"),
		ytrack("work-item", "report", "--host", "{B}"),
		ytrack("tag", "list"), ytrack("query", "list").in("work"), ytrack("tag", "create", "t").in("work/deep"),
	}
	for _, args := range [][]string{
		add,
		{"work-item", "list", "NSR-40"},
		{"work-item", "edit", "NSR-40", "115-1", "--date", "x"},
		{"work-item", "edit", "NSR-40", "115-1", "--text", "x"},
		{"work-item", "delete", "NSR-40", "115-3", "--yes"},
	} {
		s := ytrack(args...)
		steps = append(steps, s.in("work/deep"), s.onURL("{B}"), s.onURL("{A}"), s.onURL("{B}").in("work"),
			s.onURL("{B}").with("YTRACK_HOST={A}"), s.onURL("{B}").with("YTRACK_HOST={B}"), s.with("YTRACK_HOST=a b"), s.onURL("127.0.0.1:1"),
			s.onURL("127.0.0.1:1").with("YTRACK_TOKEN=perm-env"), s.onURL("{B}").with("YTRACK_TOKEN={TOKEN}"), s.with("YTRACK_TOKEN={TOKEN}"))
	}
	steps = append(steps, ytrack("work-item", "add", "NSR-40", "-d", "1h", "--date", "x").onURL("127.0.0.1:1"))
	for _, c := range []struct {
		name  string
		both  bool
		files map[string]string
	}{
		{"one has the project", false, map[string]string{"hosts.yml": open, "credentials.yml": tokens}},
		{"both have the project", true, map[string]string{"hosts.yml": open, "credentials.yml": tokens}},
		{"a host tied to a folder", false, map[string]string{"hosts.yml": fenced, "credentials.yml": tokens}},
		{"one host without a saved login", false, map[string]string{"hosts.yml": one, "credentials.yml": tokens}},
		{"no token", false, map[string]string{"hosts.yml": open}},
		{"no host", false, nil},
		{"a broken hosts.yml", false, map[string]string{"hosts.yml": "hosts: ["}},
	} {
		t.Run(c.name, func(t *testing.T) {
			ours, theirs := seededEnv(t, c.both, c.files), seededEnv(t, c.both, c.files)
			for i, s := range steps {
				t.Run(fmt.Sprintf("%d %s %s %s", i+1, strings.Join(s.args, " "), s.dir, strings.Join(s.env, " ")), func(t *testing.T) {
					var got [2]outcome
					for i, e := range []authEnv{ours, theirs} {
						got[i] = e.run(t, []string{b.rust, b.golang}[i], s)
						clean := strings.NewReplacer(e.a.Key(), "HOST-A", e.b.Key(), "HOST-B").Replace
						got[i].stdout, got[i].stderr = clean(got[i].stdout), clean(got[i].stderr)
					}
					// Two texts of other libraries, which the shared code words its own way:
					// what is wrong in a YAML file, and HTTP where TLS was expected.
					if c.name == "a broken hosts.yml" || strings.Contains(got[1].stderr, "HTTP response to HTTPS client") {
						if got[0].stderr == "" {
							t.Error("no error")
						}
						got[0].stderr, got[1].stderr = "", ""
					}
					compare(t, got[0], got[1])
				})
			}
		})
	}
}

// onTerminal runs a command line on a pseudo-terminal of that width, which
// does not echo what is typed.
func onTerminal(t *testing.T, bin string, width int, input string, env, args []string) outcome {
	t.Helper()
	if _, err := exec.LookPath("script"); err != nil || runtime.GOOS != "linux" {
		t.Skip("needs util-linux's script")
	}
	words := []string{"'" + bin + "'"}
	for _, a := range args {
		words = append(words, "'"+strings.ReplaceAll(a, "'", `'\''`)+"'")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 60*time.Second)
	defer cancel()
	line := fmt.Sprintf("stty -echo rows 40 cols %d; exec %s", width, strings.Join(words, " "))
	cmd := exec.CommandContext(ctx, "script", "--echo", "never", "-qec", line, os.DevNull)
	cmd.Dir = t.TempDir()
	cmd.Env = append([]string{"HOME=" + cmd.Dir, "PATH=" + os.Getenv("PATH"), "TERM=xterm", "SHELL=/bin/sh", "TZ=UTC", "YTRACK_NO_UPDATE_NOTIFIER=1"}, env...)
	cmd.Stdin = strings.NewReader(input)
	out, err := cmd.CombinedOutput()
	var exit *exec.ExitError
	if err != nil && !errors.As(err, &exit) {
		t.Fatal(err)
	}
	return outcome{stdout: string(out), code: cmd.ProcessState.ExitCode()}
}

// TestParityWorkTerminal compares colors, widths and questions.
func TestParityWorkTerminal(t *testing.T) {
	b := builds(t)
	for _, c := range []struct{ line, input string }{
		{"work-item list NSR-40", ""},
		{"work-item list NSR-40 -a nobody", ""},
		{"work-item list NSR-40 --json id,duration", ""},
		{"work-item report", ""},
		{"work-item add NSR-40 -d 90m --date 2026-10-07", ""},
		{"work-item add NSR-40 -d 90x", ""},
		{"work-item edit NSR-40 115-1 -d 90m", ""},
		{"work-item delete NSR-40 115-1", "y\n"},
		{"work-item delete NSR-40 115-1", "maybe\nYES\n"},
		{"work-item delete NSR-40 115-1", "n\n"},
		{"work-item delete NSR-40 115-1", "\n"},
		{"work-item delete NSR-41 115-1", "y\n"},
		{"work-item delete NSR-40 115-1 --yes", ""},
		{"tag list", ""},
		{"tag create x", ""},
		{"query list", ""},
	} {
		for _, env := range []string{"X=1", "NO_COLOR=1"} {
			for _, width := range []int{100, 40, 12} {
				t.Run(fmt.Sprintf("%s %q %s %d", c.line, c.input, env, width), func(t *testing.T) {
					t.Parallel()
					var got [2]outcome
					for i, bin := range []string{b.rust, b.golang} {
						url, rec := workServer(t, 0)
						got[i] = onTerminal(t, bin, width, c.input, []string{env, "YTRACK_HOST=" + url, "YTRACK_TOKEN=" + fakeToken}, strings.Fields(c.line))
						got[i].stdout = strings.ReplaceAll(got[i].stdout, url, "http://fake")
						got[i].requests = rec.take()
					}
					compare(t, got[0], got[1])
				})
			}
		}
	}
}
