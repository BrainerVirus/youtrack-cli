package customfields

import (
	"cmp"
	"fmt"
	"regexp"
	"slices"
	"strings"
	"unicode"
	"unicode/utf8"
)

// Resolution rules, shared by field names, bundle values and users. A typed
// text is matched in steps, and the first step with any match decides:
//
//  1. exactly;
//  2. ignoring case;
//  3. for field names, ignoring separators (space, -, _, .) and a plural
//     "s", "es" or "ies" ending; for values, ignoring dash variants (– — -),
//     repeated spaces and the spaces before a comma, then as a whole-word
//     prefix ("Nov 30 – Dec 13" of "Nov 30 – Dec 13, 2026", never "Nov 1"
//     of "Nov 16" nor "2.1" of "2.1.5" or "2.1 – 2.2"; see wordPrefix);
//     for users,
//     an e-mail address, then a full name.
//
// A step with one match resolves the text; steps 1 and 2 silently, step 3
// through EncodeOptions.Note, so the substitution is never hidden. A step
// with several matches is an error that lists them: ytrack never guesses
// between two. With no match at all, close candidates (a partial-word
// prefix, a substring, or an edit distance of at most 2) are only ever
// suggested ("did you mean …?"), never written.

// maxSuggested caps the candidates a "did you mean" names.
const maxSuggested = 3

// ResolveField returns the definition a typed field name means (see the
// resolution rules above), and a note when it is not the name as typed
// apart from case.
func ResolveField(defs []Definition, name, project string) (Definition, string, error) {
	if d, note, ok, err := resolveLocalized(defs, name, project); ok {
		return d, note, err
	}
	names := make([]string, len(defs))
	for i, d := range defs {
		names[i] = d.Name
	}
	byName := func(n string) Definition { return defs[slices.Index(names, n)] }
	steps := []func(string) bool{
		func(n string) bool { return n == name },
		func(n string) bool { return strings.EqualFold(n, name) },
		func(n string) bool { return sameFieldName(n, name) },
	}
	for i, step := range steps {
		found := slices.DeleteFunc(slices.Clone(names), func(n string) bool { return !step(n) })
		switch {
		case len(found) == 1 && i < 2:
			return byName(found[0]), "", nil
		case len(found) == 1:
			return byName(found[0]), fmt.Sprintf("using field %q for %q", found[0], name), nil
		case len(found) > 1:
			return Definition{}, "", &UnknownFieldError{Name: name, Project: project, Valid: names, Ambiguous: true, Suggest: found}
		}
	}
	return Definition{}, "", &UnknownFieldError{Name: name, Project: project, Valid: names, Suggest: closeNames(names, name, fieldKey)}
}

// resolveLocalized matches name against the fields' names and localized
// names (LocalizedName) exactly, then ignoring case. ok is false when no
// field has a localized name that decides the match, so the other rules
// apply unchanged; a match by a localized name is noted, and a name that is
// one field's name and another's localized name is refused, naming both.
func resolveLocalized(defs []Definition, name, project string) (Definition, string, bool, error) {
	for _, eq := range []func(a, b string) bool{func(a, b string) bool { return a == b }, strings.EqualFold} {
		var found []int
		var how []string
		alias := false
		for i, d := range defs {
			canonical := eq(d.Name, name)
			byLocal := d.LocalizedName != "" && eq(d.LocalizedName, name)
			if !canonical && !byLocal {
				continue
			}
			found = append(found, i)
			if canonical {
				how = append(how, fmt.Sprintf("%q", d.Name))
			} else {
				how = append(how, fmt.Sprintf("%q (shown as %q)", d.Name, d.LocalizedName))
				alias = true
			}
		}
		switch {
		case len(found) == 0:
			continue
		case !alias:
			return Definition{}, "", false, nil
		case len(found) == 1:
			d := defs[found[0]]
			return d, fmt.Sprintf("using field %q for %q (its name in the instance's language)", d.Name, name), true, nil
		}
		suggest := make([]string, len(found))
		for i, f := range found {
			suggest[i] = defs[f].Name
		}
		return Definition{}, "", true, &UnknownFieldError{
			Name: name, Project: project, Ambiguous: true, Suggest: suggest,
			Why: fmt.Sprintf("%q names more than one field: %s", name, strings.Join(how, " and ")),
		}
	}
	return Definition{}, "", false, nil
}

// UnknownFieldError is a field name the project does not have, or that
// could mean more than one of its fields.
type UnknownFieldError struct {
	Name, Project string
	Valid         []string
	// Suggest are the closest field names, best first.
	Suggest []string
	// Ambiguous is set when Name matches every field in Suggest equally.
	Ambiguous bool
	// Why says how Name matches more than one field, when one of them by
	// its localized name.
	Why string
}

func (e *UnknownFieldError) Error() string {
	if e.Why != "" {
		return fmt.Sprintf("%s; ytrack does not guess, so give the field's name (`ytrack project fields %s` shows them)", e.Why, e.Project)
	}
	if e.Ambiguous {
		return fmt.Sprintf("project %s has no custom field %q, and it could mean more than one; %s (`ytrack project fields %s` shows their types and values)",
			e.Project, e.Name, didYouMean(e.Suggest), e.Project)
	}
	msg := fmt.Sprintf("project %s has no custom field %q", e.Project, e.Name)
	if len(e.Suggest) > 0 {
		msg += "; " + didYouMean(e.Suggest)
	}
	return msg + fmt.Sprintf(" (`ytrack project fields %s` shows their types and values); its fields:\n  %s",
		e.Project, strings.Join(e.Valid, "\n  "))
}

// didYouMean renders candidates as `did you mean "a", "b" or "c"?`, each
// once; candidates that differ only by case are distinct.
func didYouMean(cands []string) string {
	var q []string
	for _, c := range cands {
		if s := fmt.Sprintf("%q", c); !slices.Contains(q, s) {
			q = append(q, s)
		}
	}
	if len(q) == 1 {
		return "did you mean " + q[0] + "?"
	}
	return "did you mean " + strings.Join(q[:len(q)-1], ", ") + " or " + q[len(q)-1] + "?"
}

// fieldKey is a field name without case or separators.
func fieldKey(s string) string {
	var b strings.Builder
	for _, r := range strings.ToLower(s) {
		if !unicode.IsSpace(r) && !strings.ContainsRune("-_.", r) && !isDash(r) {
			b.WriteRune(r)
		}
	}
	return b.String()
}

// sameFieldName reports whether two field names differ only in case,
// separators and a plural ending.
func sameFieldName(a, b string) bool {
	a, b = fieldKey(a), fieldKey(b)
	return a != "" && (a == b || pluralOf(a, b) || pluralOf(b, a))
}

// pluralOf reports whether p is an English plural of s.
func pluralOf(p, s string) bool {
	if p == s+"s" || p == s+"es" {
		return true
	}
	stem, ok := strings.CutSuffix(s, "y")
	return ok && p == stem+"ies"
}

func isDash(r rune) bool { return r == '-' || unicode.Is(unicode.Pd, r) || r == '−' }

// valueKeyOf normalises a value: lower case, every dash a hyphen, runs of
// spaces one space and no space before a comma. A comma keeps whether a
// space follows it: "Q3 , 2026" is "q3, 2026", but "Q3,2026" stays "q3,2026",
// since in a list an unspaced comma separates two values (splitList).
func valueKeyOf(s string) string {
	var b strings.Builder
	for _, r := range strings.ToLower(s) {
		if isDash(r) {
			r = '-'
		}
		b.WriteRune(r)
	}
	return strings.ReplaceAll(strings.Join(strings.Fields(b.String()), " "), " ,", ",")
}

// userKeyOf is valueKeyOf for users' full names and e-mail addresses, with a
// comma always followed by one space: "Doe,Zed" and "Doe , Zed" are both
// "doe, zed", since a list of logins never contains a comma.
func userKeyOf(s string) string {
	return valueKeyOf(strings.ReplaceAll(s, ",", ", "))
}

// versionLike matches a normalised typed value that reads as a version
// number, such as "2.1" or "v1".
var versionLike = regexp.MustCompile(`^v?\d+(\.\d+)*$`)

// wordPrefix reports whether p is a prefix of s, both normalised by
// valueKeyOf, that ends at a word boundary of s: s continues with a space,
// a spaced dash (" - ") or a comma and a space, then a letter or a digit.
// A version-like p (versionLike) only takes the comma: "2.1 – 2.2" and
// "v2 beta" are other versions, "3.0, 2026" a qualified one. So "In" is a
// prefix of "In Progress", "Nov 30 – Dec 13" of "Nov 30 – Dec 13, 2026" and
// "Sprint 1" of "Sprint 1, 2026", but "2.1" is not one of "2.1.5" or
// "2.1—2.2", "v1" of "v1-rc", "Release 1" of "Release 1/hotfix" or
// "Release 1-/hotfix", nor "Fixed" of "Fixed (QA)", "Fixed-(QA)" or
// "Fixed,(QA)": those name a different value, not a longer name of the same
// one.
func wordPrefix(s, p string) bool {
	if p == "" || len(p) >= len(s) || !strings.HasPrefix(s, p) {
		return false
	}
	rest := s[len(p):]
	var after string
	switch {
	case strings.HasPrefix(rest, ", "):
		after = rest[2:]
	case versionLike.MatchString(p):
		return false
	case strings.HasPrefix(rest, " - "):
		after = rest[3:]
	case strings.HasPrefix(rest, " "):
		after = rest[1:]
	default:
		return false
	}
	next, _ := utf8.DecodeRuneInString(after)
	return unicode.IsLetter(next) || unicode.IsDigit(next)
}

// pickValue finds v among names by the value rules. It returns the name,
// whether a note is due, and, when nothing or several match, the candidates
// to suggest and whether they are an ambiguity.
func pickValue(names []string, v string) (name string, noted bool, cands []string, ambiguous bool) {
	key := valueKeyOf(v)
	steps := []func(string) bool{
		func(n string) bool { return n == v },
		func(n string) bool { return strings.EqualFold(n, v) },
		func(n string) bool { return valueKeyOf(n) == key },
		func(n string) bool { return wordPrefix(valueKeyOf(n), key) },
	}
	for i, step := range steps {
		found := slices.DeleteFunc(slices.Clone(names), func(n string) bool { return !step(n) })
		switch {
		case len(found) == 1:
			return found[0], i >= 2, nil, false
		case len(found) > 1:
			return "", false, found, true
		}
	}
	return "", false, closeNames(names, v, valueKeyOf), false
}

// closeNames are the names close to typed but not close enough to use: a
// prefix or substring of the normalised name, else within an edit distance
// of 2, best first, at most maxSuggested.
func closeNames(names []string, typed string, key func(string) string) []string {
	t := key(typed)
	if t == "" {
		return nil
	}
	type cand struct {
		name string
		rank int
	}
	var cs []cand
	for _, n := range names {
		k := key(n)
		switch {
		case strings.HasPrefix(k, t):
			cs = append(cs, cand{n, 0})
		case len(t) >= 3 && strings.Contains(k, t):
			cs = append(cs, cand{n, 1})
		default:
			if d := editDistance(k, t); d <= 2 && d < len(t) {
				cs = append(cs, cand{n, 1 + d})
			}
		}
	}
	slices.SortStableFunc(cs, func(a, b cand) int { return cmp.Compare(a.rank, b.rank) })
	out := make([]string, 0, maxSuggested)
	for _, c := range cs {
		if len(out) == maxSuggested {
			break
		}
		out = append(out, c.name)
	}
	return out
}

// editDistance is the Levenshtein distance between a and b, in runes.
func editDistance(a, b string) int {
	ra, rb := []rune(a), []rune(b)
	prev := make([]int, len(rb)+1)
	cur := make([]int, len(rb)+1)
	for j := range prev {
		prev[j] = j
	}
	for i := 1; i <= len(ra); i++ {
		cur[0] = i
		for j := 1; j <= len(rb); j++ {
			cost := 1
			if ra[i-1] == rb[j-1] {
				cost = 0
			}
			cur[j] = min(prev[j]+1, cur[j-1]+1, prev[j-1]+cost)
		}
		prev, cur = cur, prev
	}
	return prev[len(rb)]
}

// pickUser finds the login v means among users: a login exactly or
// ignoring case, else one user's e-mail, else one user's full name
// (ignoring case and repeated spaces).
func pickUser(users []User, v string) (login string, noted bool, cands []string, ambiguous bool) {
	steps := []func(User) bool{
		func(u User) bool { return u.Login == v },
		func(u User) bool { return strings.EqualFold(u.Login, v) },
		func(u User) bool { return u.Email != "" && strings.EqualFold(u.Email, v) },
		func(u User) bool { return u.FullName != "" && userKeyOf(u.FullName) == userKeyOf(v) },
	}
	for i, step := range steps {
		var found []string
		for _, u := range users {
			if step(u) {
				found = append(found, u.Login)
			}
		}
		switch {
		case len(found) == 1:
			return found[0], i >= 2, nil, false
		case len(found) > 1:
			return "", false, found, true
		}
	}
	key := userKeyOf(v)
	for _, u := range users {
		if len(cands) == maxSuggested {
			break
		}
		if key != "" && (strings.Contains(strings.ToLower(u.Login), key) || strings.Contains(userKeyOf(u.FullName), key)) {
			cands = append(cands, u.Login)
		}
	}
	return "", false, cands, false
}
