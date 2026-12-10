// Package api implements `ytrack api`, the raw REST escape hatch, modelled on
// `gh api` from github.com/cli/cli (MIT).
package api

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"regexp"
	"sort"
	"strconv"
	"strings"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/youtrack-cli/internal/clierr"
	"github.com/BrainerVirus/youtrack-cli/internal/output"
	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/transport"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmdutil"
)

// DefaultPageSize is the $top used by --paginate when the path sets none.
const DefaultPageSize = 100

type options struct {
	path        string
	method      string
	rawFields   []string
	magicFields []string
	headers     []string
	input       string
	fields      string
	paginate    bool
	slurp       bool
	jq          string
	template    string
	silent      bool
	include     bool
}

// NewCmdAPI returns the api command.
func NewCmdAPI(f *cmdutil.Factory) *cobra.Command {
	opts := &options{}
	cmd := &cobra.Command{
		Use:   "api <path>",
		Short: "Make an authenticated YouTrack REST API request",
		Long: `Make an authenticated request to the YouTrack REST API and print the response.

The path is relative to the REST root and may omit the /api prefix:
"/issues", "issues" and "/api/issues" are the same request. Query parameters
in the path, such as fields=..., are sent as written.

YouTrack returns only the attributes named in the fields query parameter; use
--fields to set it, e.g. --fields 'idReadable,summary,reporter(login)'.

-f/--raw-field adds a string parameter. -F/--field adds a typed parameter:
true, false, null and integers become JSON values, and "@file" reads the value
from a file ("@-" from stdin). Keys nest: -F 'project[id]=0-0'. Parameters go
in the query string for GET and in a JSON body otherwise. Passing parameters
switches the default method from GET to POST, so a read with parameters needs
-X GET: a POST to /issues creates an issue. Without -X, parameters that only
read (query, fields, customFields, $top, $skip) are refused rather than sent
as a POST: add -X GET to read or -X POST to send the POST.

A request with a body (--input, or -f/-F on a method other than GET) is sent
with "Content-Type: application/json" unless -H sets another Content-Type.

--paginate (GET only) follows YouTrack's $skip/$top paging and prints all
items as one JSON array (--slurp is accepted for gh compatibility; it is the
default). It stops at an empty page or at a page shorter than both the
requested $top and the first page, so a server-side cap on $top does not end
paging early. --jq and --template apply to the merged array.

With --include, the status line and headers are printed to stdout even when
the request fails; the error itself still goes to stderr.`,
		Example: `  $ ytrack api /users/me --fields login,fullName
  $ ytrack api /issues -X GET -f query='project: APP #Unresolved' --fields idReadable,summary --paginate
  $ ytrack api /issues --fields idReadable --jq '.[].idReadable'
  $ ytrack api /issues -F 'project[id]=0-0' -f summary='New issue'
  $ ytrack api /commands --input command.json`,
		Args: cmdutil.ExactArgs(1, "expected one argument: the API path, e.g. /issues"),
		RunE: func(cmd *cobra.Command, args []string) error {
			opts.path = args[0]
			if !cmd.Flags().Changed("method") && (len(opts.rawFields) > 0 || len(opts.magicFields) > 0 || opts.input != "") {
				if opts.input == "" && onlyReadParams(opts.rawFields, opts.magicFields) {
					return clierr.FlagErrorf("-f/-F without -X sends a POST, which creates or changes data (a POST to /issues creates an issue); " +
						"these parameters only read: add -X GET to read, or -X POST to send the POST")
				}
				opts.method = http.MethodPost
			}
			opts.method = strings.ToUpper(opts.method)
			if err := cmdutil.MutuallyExclusive("cannot use `--jq` and `--template` together", opts.jq != "", opts.template != ""); err != nil {
				return err
			}
			if opts.paginate && opts.method != http.MethodGet {
				return clierr.FlagErrorf("--paginate only works with GET requests")
			}
			if opts.slurp && !opts.paginate {
				return clierr.FlagErrorf("--slurp requires --paginate")
			}
			if opts.input == "-" && readsStdin(opts.magicFields) {
				return clierr.FlagErrorf("--input - and a -F value of @- cannot both read standard input")
			}
			return run(cmd, f, opts)
		},
	}
	fl := cmd.Flags()
	fl.StringVarP(&opts.method, "method", "X", http.MethodGet, "HTTP `method` for the request")
	fl.StringArrayVarP(&opts.rawFields, "raw-field", "f", nil, "Add a string parameter in `key=value` format")
	fl.StringArrayVarP(&opts.magicFields, "field", "F", nil, "Add a typed parameter in `key=value` format")
	fl.StringArrayVarP(&opts.headers, "header", "H", nil, "Add a request header in `key:value` format")
	fl.StringVar(&opts.input, "input", "", "The `file` to use as the request body (\"-\" for stdin)")
	fl.StringVar(&opts.fields, "fields", "", "Set YouTrack's fields= query parameter to this `projection`")
	fl.BoolVar(&opts.paginate, "paginate", false, "Fetch all pages with $skip/$top and print one JSON array")
	fl.BoolVar(&opts.slurp, "slurp", false, "With --paginate, print one JSON array (the default; for gh compatibility)")
	fl.StringVarP(&opts.jq, "jq", "q", "", "Filter the response with a jq `expression`")
	fl.StringVarP(&opts.template, "template", "t", "", "Format the response with a Go `template`")
	fl.BoolVar(&opts.silent, "silent", false, "Do not print the response body")
	fl.BoolVarP(&opts.include, "include", "i", false, "Print the HTTP status and response headers before the body")
	return cmd
}

func run(cmd *cobra.Command, f *cmdutil.Factory, opts *options) error {
	ios := f.IOStreams
	client, host, err := f.APIClient()
	if err != nil {
		return err
	}
	path, rawQuery, err := NormalizePath(opts.path, host.URL)
	if err != nil {
		return clierr.FlagErrorWrap(err)
	}
	if opts.fields != "" {
		if hasParam(rawQuery, "fields") {
			return clierr.FlagErrorf("--fields conflicts with fields= in the path")
		}
		rawQuery = appendParam(rawQuery, "fields", opts.fields)
	}

	params, err := parseFields(opts.rawFields, opts.magicFields, ios.In)
	if err != nil {
		return clierr.FlagErrorWrap(err)
	}

	var body io.Reader
	switch {
	case opts.input != "":
		b, err := readUserFile(opts.input, ios.In)
		if err != nil {
			return err
		}
		body = bytes.NewReader(b)
		if rawQuery, err = addQueryParams(rawQuery, params); err != nil {
			return clierr.FlagErrorWrap(err)
		}
	case opts.method == http.MethodGet || opts.method == http.MethodHead:
		if rawQuery, err = addQueryParams(rawQuery, params); err != nil {
			return clierr.FlagErrorWrap(err)
		}
	case len(params) > 0:
		b, err := json.Marshal(params)
		if err != nil {
			return fmt.Errorf("encoding parameters: %w", err)
		}
		body = bytes.NewReader(b)
	}

	headers := http.Header{}
	for _, h := range opts.headers {
		name, value, ok := strings.Cut(h, ":")
		if !ok || strings.TrimSpace(name) == "" {
			return clierr.FlagErrorf("header %q must be in key:value format", h)
		}
		headers.Add(strings.TrimSpace(name), strings.TrimSpace(value))
	}
	// YouTrack answers 415 to a body without a JSON content type; like gh api,
	// default it for --input as well as -f/-F, and let -H override it.
	if body != nil && headers.Get("Content-Type") == "" {
		headers.Set("Content-Type", "application/json")
	}

	format := output.Format{JQ: opts.jq, Template: opts.template}

	send := func(ctx context.Context, query string) (*http.Response, error) {
		u := client.URL(path)
		if query != "" {
			u += "?" + query
		}
		req, err := http.NewRequestWithContext(ctx, opts.method, u, body)
		if err != nil {
			return nil, err
		}
		for name, values := range headers {
			req.Header[name] = values
		}
		resp, err := client.Do(req)
		if err != nil {
			return nil, err
		}
		if opts.include {
			printHeaders(ios.Out, resp)
		}
		if err := client.CheckResponse(resp); err != nil {
			_ = resp.Body.Close()
			return nil, err
		}
		return resp, nil
	}

	if !opts.paginate {
		resp, err := send(cmd.Context(), rawQuery)
		if err != nil {
			return err
		}
		defer func() { _ = resp.Body.Close() }()
		if resp.StatusCode == http.StatusNoContent || opts.method == http.MethodHead {
			return nil
		}
		if opts.silent {
			_, err = io.Copy(io.Discard, resp.Body)
			return err
		}
		if isJSON(resp) || format != (output.Format{}) {
			b, err := io.ReadAll(resp.Body)
			if err != nil {
				return err
			}
			hintFields(ios.ErrOut, rawQuery, b)
			return output.WriteJSON(ios, bytes.NewReader(b), format)
		}
		return output.Copy(ios, resp.Body)
	}

	items, err := paginate(cmd.Context(), client, path, rawQuery, send)
	if err != nil {
		return err
	}
	if opts.silent {
		return nil
	}
	merged, err := json.Marshal(items)
	if err != nil {
		return err
	}
	merged = append(merged, '\n')
	hintFields(ios.ErrOut, rawQuery, merged)
	return output.WriteJSON(ios, bytes.NewReader(merged), format)
}

// hintFields says on stderr how to get attributes when YouTrack sent only
// $type and id because the request named no fields (#53): `api /users/me
// --jq .login` otherwise prints an empty line and exits 0.
func hintFields(w io.Writer, rawQuery string, body []byte) {
	if q, err := url.ParseQuery(rawQuery); err == nil && q.Has("fields") {
		return
	}
	if !onlyTypeAndID(body) {
		return
	}
	_, _ = fmt.Fprintln(w, "ytrack: YouTrack returned only $type and id; name the attributes you need with --fields, e.g. --fields login,fullName")
}

// onlyTypeAndID reports whether body is an object, or a non-empty array of
// objects, with no keys but $type and id.
func onlyTypeAndID(body []byte) bool {
	var v any
	if json.Unmarshal(body, &v) != nil {
		return false
	}
	bare := func(x any) bool {
		m, ok := x.(map[string]any)
		if !ok {
			return false
		}
		for k := range m {
			if k != "$type" && k != "id" {
				return false
			}
		}
		return true
	}
	if list, ok := v.([]any); ok {
		if len(list) == 0 {
			return false
		}
		for _, x := range list {
			if !bare(x) {
				return false
			}
		}
		return true
	}
	return bare(v)
}

// paginate requests pages with $skip/$top and returns all items (see
// transport.Paginate). $skip and $top already in the path set the start and
// page size.
func paginate(ctx context.Context, client *transport.Client, path, rawQuery string, send func(context.Context, string) (*http.Response, error)) ([]json.RawMessage, error) {
	skip, top := 0, DefaultPageSize
	rest := make([]string, 0)
	for part := range strings.SplitSeq(rawQuery, "&") {
		if part == "" {
			continue
		}
		key, value, _ := strings.Cut(part, "=")
		key, _ = url.QueryUnescape(key)
		switch key {
		case "$skip":
			n, err := strconv.Atoi(value)
			if err != nil || n < 0 {
				return nil, clierr.FlagErrorf("invalid $skip %q", value)
			}
			skip = n
		case "$top":
			n, err := strconv.Atoi(value)
			if err != nil || n <= 0 {
				return nil, clierr.FlagErrorf("invalid $top %q", value)
			}
			top = n
		default:
			rest = append(rest, part)
		}
	}
	base := strings.Join(rest, "&")

	return transport.Paginate(ctx, client, skip, top, 0, func(ctx context.Context, skip, top int) ([]json.RawMessage, error) {
		q := fmt.Sprintf("$skip=%d&$top=%d", skip, top)
		if base != "" {
			q = base + "&" + q
		}
		resp, err := send(ctx, q)
		if err != nil {
			return nil, err
		}
		defer func() { _ = resp.Body.Close() }()
		var page []json.RawMessage
		if err := json.NewDecoder(resp.Body).Decode(&page); err != nil {
			return nil, fmt.Errorf("--paginate needs an endpoint that returns a JSON array (a collection such as /issues or /users); %s returned something else: drop --paginate", path)
		}
		return page, nil
	})
}

func readsStdin(magicFields []string) bool {
	for _, f := range magicFields {
		if _, v, ok := strings.Cut(f, "="); ok && v == "@-" {
			return true
		}
	}
	return false
}

var jsonContentType = regexp.MustCompile(`[/+]json(;|$)`)

func isJSON(resp *http.Response) bool {
	return jsonContentType.MatchString(resp.Header.Get("Content-Type"))
}

// NormalizePath splits a user-supplied API path into a path starting with /api
// and the raw query. "/issues", "issues" and "/api/issues" all become
// "/api/issues". An absolute URL is accepted only on the configured host.
func NormalizePath(p, serviceURL string) (path, rawQuery string, err error) {
	if strings.Contains(p, "://") {
		rest, err := relativeToService(p, serviceURL)
		if err != nil {
			return "", "", err
		}
		p = rest
	}
	path, rawQuery, _ = strings.Cut(p, "?")
	if !strings.HasPrefix(path, "/") {
		path = "/" + path
	}
	if path != "/api" && !strings.HasPrefix(path, "/api/") {
		path = "/api" + strings.TrimSuffix(path, "/")
		if path == "/api/" {
			path = "/api"
		}
	}
	return path, rawQuery, nil
}

// relativeToService strips the service URL from an absolute URL, comparing
// scheme and host case-insensitively and the path prefix by segment. It fails
// for URLs elsewhere, so the token is never sent to another origin.
func relativeToService(raw, serviceURL string) (string, error) {
	u, err := url.Parse(raw)
	if err != nil {
		return "", fmt.Errorf("invalid URL %q: %w", raw, err)
	}
	base, err := url.Parse(serviceURL)
	if err != nil {
		return "", err
	}
	prefix := strings.TrimRight(base.Path, "/")
	if !strings.EqualFold(u.Scheme, base.Scheme) || !strings.EqualFold(u.Host, base.Host) ||
		(prefix != "" && u.Path != prefix && !strings.HasPrefix(u.Path, prefix+"/")) {
		return "", fmt.Errorf("URL %q is not on the configured host %s; pass a path such as /issues", raw, serviceURL)
	}
	rest := strings.TrimPrefix(u.EscapedPath(), prefix)
	if u.RawQuery != "" {
		rest += "?" + u.RawQuery
	}
	return rest, nil
}

func hasParam(rawQuery, name string) bool {
	for part := range strings.SplitSeq(rawQuery, "&") {
		key, _, _ := strings.Cut(part, "=")
		if key == name {
			return true
		}
	}
	return false
}

// escapeValue query-escapes v but keeps the characters YouTrack's fields
// syntax uses, so URLs stay readable in --debug output.
func escapeValue(v string) string {
	return strings.NewReplacer("%28", "(", "%29", ")", "%2C", ",", "%24", "$").Replace(url.QueryEscape(v))
}

func appendParam(rawQuery, key, value string) string {
	kv := escapeValue(key) + "=" + escapeValue(value)
	if rawQuery == "" {
		return kv
	}
	return rawQuery + "&" + kv
}

// addQueryParams appends -f/-F parameters to the query. Arrays repeat the key,
// which is how YouTrack reads multi-valued parameters.
func addQueryParams(rawQuery string, params map[string]any) (string, error) {
	keys := make([]string, 0, len(params))
	for k := range params {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	for _, k := range keys {
		values, ok := params[k].([]any)
		if !ok {
			values = []any{params[k]}
		}
		for _, v := range values {
			s, err := scalarString(k, v)
			if err != nil {
				return "", err
			}
			rawQuery = appendParam(rawQuery, k, s)
		}
	}
	return rawQuery, nil
}

func scalarString(key string, v any) (string, error) {
	switch v := v.(type) {
	case nil:
		return "", nil
	case string:
		return v, nil
	case int:
		return strconv.Itoa(v), nil
	case bool:
		return strconv.FormatBool(v), nil
	default:
		return "", fmt.Errorf("parameter %q: nested values are only allowed in a request body (use -X POST)", key)
	}
}

func printHeaders(w io.Writer, resp *http.Response) {
	fmt.Fprintf(w, "%s %s\n", resp.Proto, resp.Status)
	names := make([]string, 0, len(resp.Header))
	for name := range resp.Header {
		names = append(names, name)
	}
	sort.Strings(names)
	for _, name := range names {
		fmt.Fprintf(w, "%s: %s\n", name, strings.Join(resp.Header[name], ", "))
	}
	fmt.Fprintln(w)
}

// readParams are query parameters that only shape a read; a POST built from
// them alone is almost always a read missing -X GET (#51).
var readParams = map[string]bool{"query": true, "fields": true, "$top": true, "$skip": true, "customFields": true}

// onlyReadParams reports whether every -f/-F key is a read parameter.
func onlyReadParams(fieldSets ...[]string) bool {
	for _, fields := range fieldSets {
		for _, field := range fields {
			key, _, _ := strings.Cut(field, "=")
			if !readParams[key] {
				return false
			}
		}
	}
	return true
}
