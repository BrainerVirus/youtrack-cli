package ghtemplate_test

import (
	"bytes"
	"strings"
	"testing"

	upstream "github.com/cli/go-gh/v2/pkg/template"

	"github.com/BrainerVirus/youtrack-cli/internal/output/ghtemplate"
)

// render runs tmpl over input the way output.WriteJSON does: Parse, Execute,
// Flush, stopping at the first error.
func render(tmpl, input string, width int, color bool, upstreamImpl bool) (string, error) {
	var out bytes.Buffer
	var parse func(string) error
	var execute func() error
	var flush func() error
	if upstreamImpl {
		t := upstream.New(&out, width, color)
		parse, execute, flush = t.Parse, func() error { return t.Execute(strings.NewReader(input)) }, t.Flush
	} else {
		t := ghtemplate.New(&out, width, color)
		parse, execute, flush = t.Parse, func() error { return t.Execute(strings.NewReader(input)) }, t.Flush
	}
	if err := parse(tmpl); err != nil {
		return out.String(), err
	}
	if err := execute(); err != nil {
		return out.String(), err
	}
	err := flush()
	return out.String(), err
}

// Given any --template, ytrack's port renders exactly what go-gh's template
// package (which links sprig) renders: the same output and the same error.
func TestTemplateMatchesGoGh(t *testing.T) {
	const input = `[
		{"id":"DEMO-1","summary":"Fix the login page","state":"Open","votes":3,"ratio":0.5,"draft":false,
		 "created":"2026-01-02T15:04:05Z","tags":[{"name":"ui"},{"name":"bug"}],"body":"line one\nline two","none":null},
		{"id":"DEMO-22","summary":"A much longer summary that needs to be truncated in a table","state":"Fixed","votes":0,
		 "ratio":1,"draft":true,"created":"2025-06-30T00:00:00Z","tags":[],"body":"single","none":null}
	]`
	templates := []string{
		// the five functions sprig provides
		`{{range .}}{{contains "login" .summary}} {{contains .summary "login"}}{{"\n"}}{{end}}`,
		`{{range .}}{{hasPrefix "DEMO-1" .id}} {{hasSuffix "2" .id}} {{hasPrefix "" .id}}{{"\n"}}{{end}}`,
		`{{range .}}{{regexMatch "^DEMO-[0-9]$" .id}} {{regexMatch "(" .id}}{{"\n"}}{{end}}`,
		`{{range .}}{{replace "DEMO" "X" .id}} {{replace "" "-" .state}} {{.summary | replace " " "_"}}{{"\n"}}{{end}}`,
		`{{range .}}{{if and (contains "o" .state) (not .draft)}}{{.id}}{{end}}{{end}}`,
		// wrong argument types and counts: the error text names the types
		`{{range .}}{{contains "1" .votes}}{{end}}`,
		`{{range .}}{{hasPrefix .none .id}}{{end}}`,
		`{{range .}}{{regexMatch "x" .tags}}{{end}}`,
		`{{replace "a" "b"}}`,
		`{{contains "a" "b" "c"}}`,
		// gh's own functions, which the port does not change
		`{{range .}}{{tablerow .id (truncate 12 .summary) .state .votes .ratio .draft .none}}{{end}}{{tablerender}}after`,
		`{{range .}}{{tablerow .id .body}}{{end}}`,
		`{{range .}}{{.id | color "green"}} {{autocolor "red" .state}} {{hyperlink "https://x.test" .id}}{{"\n"}}{{end}}`,
		`{{range .}}{{join "," (pluck "name" .tags)}};{{end}}`,
		`{{range .}}{{timefmt "2006-01-02" .created}} {{truncate 5 .none}}{{"\n"}}{{end}}`,
		`{{range .}}{{timeago .summary}}{{end}}`,
		`{{range .}}{{tablerow .tags}}{{end}}`,
		`{{.nope}`,
		`{{nosuchfunc .}}`,
	}
	for _, tmpl := range templates {
		for _, color := range []bool{false, true} {
			want, wantErr := render(tmpl, input, 40, color, true)
			got, gotErr := render(tmpl, input, 40, color, false)
			if got != want {
				t.Errorf("%s (color %v)\n got: %q\nwant: %q", tmpl, color, got, want)
			}
			if errString(gotErr) != errString(wantErr) {
				t.Errorf("%s (color %v)\n got error: %v\nwant error: %v", tmpl, color, gotErr, wantErr)
			}
		}
	}
}

func errString(err error) string {
	if err == nil {
		return "<nil>"
	}
	return err.Error()
}
