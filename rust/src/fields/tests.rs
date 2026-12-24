//! The Go encoder's unit tests (customfields/{write,resolve,localized}_test.go).

use super::super::resolve::resolve_field;
use super::*;

fn definition(json: &str) -> Definition {
    serde_json::from_str(json).unwrap()
}

/// A field that can be empty, with these bundle values.
fn field(name: &str, field_type: &str, values: &[&str]) -> Definition {
    let values: Vec<String> = values
        .iter()
        .map(|v| match v.strip_prefix('!') {
            Some(old) => format!("{{\"name\":{old:?},\"archived\":true}}"),
            None => format!("{{\"name\":{v:?}}}"),
        })
        .collect();
    definition(&format!(
        r#"{{"canBeEmpty":true,"field":{{"name":{name:?},"fieldType":{{"id":{field_type:?}}}}},"bundle":{{"values":[{}]}}}}"#,
        values.join(",")
    ))
}

/// A field for several users, given as login, full name and e-mail.
fn users(all: &[(&str, &str, &str)]) -> Definition {
    let mut d = definition(
        r#"{"canBeEmpty":true,"field":{"name":"Assignees","fieldType":{"id":"user[*]"}}}"#,
    );
    let user = |(login, full_name, email): &(&str, &str, &str)| User {
        login: login.to_string(),
        full_name: full_name.to_string(),
        email: email.to_string(),
    };
    d.users = Some(all.iter().map(user).collect());
    d
}

fn write(d: &Definition, raw: &str) -> (std::result::Result<Write, String>, Vec<String>) {
    let mut notes = vec![];
    let zone = TimeZone::fixed(jiff::tz::offset(2));
    let mut cx = Context {
        zone: &zone,
        note: &mut |s| notes.push(s.to_string()),
        me: &mut || Ok("jdoe".into()),
    };
    let done = d.encode(raw, &mut cx).map_err(|f| f.message().to_string());
    (done, notes)
}

/// The JSON or the command a text is written as, or the error.
fn sent(d: &Definition, raw: &str) -> String {
    match write(d, raw).0 {
        Err(why) => why,
        Ok(w) => w.command().unwrap_or_else(|| {
            let mut out = String::new();
            w.json(&mut out).unwrap();
            out
        }),
    }
}

/// The names or logins a text is written as.
fn values(d: &Definition, raw: &str) -> Vec<String> {
    let one = |item: Item| match item {
        Item::Name(s) | Item::Login(s) => s,
        item => panic!("{item:?}"),
    };
    match write(d, raw).0.map(|w| w.how) {
        Ok(How::Rest(_, Value::Many(all))) => all.into_iter().map(one).collect(),
        Ok(How::Rest(_, Value::One(item))) => vec![one(item)],
        other => panic!("{raw}: {other:?}"),
    }
}

fn refused(d: &Definition, raw: &str, want: &str) {
    match write(d, raw).0 {
        Err(why) => assert!(why.contains(want), "{raw}: {why}"),
        Ok(w) => panic!("{raw}: wrote {w:?}"),
    }
}

#[test]
fn given_a_wire_definition_it_keeps_what_a_write_needs() {
    let d = field("Fix versions", "version[*]", &["!2026.2", "2026.3"]);
    assert_eq!(
        (d.kind, d.multi, d.can_be_empty),
        (Kind::Version, true, true)
    );
    assert_eq!(
        (d.values, d.archived),
        (vec!["2026.3".into()], vec!["2026.2".into()])
    );
    for (raw, want) in [
        (r#"[{"name":"Normal"},{"name":"Minor"}]"#, "Normal,Minor"),
        (r#"[{"login":"jroe","fullName":"Jane Roe"}]"#, "jroe"),
        (r#"{"name":"Bug"}"#, "Bug"),
        ("null", ""),
        ("[]", ""),
    ] {
        let d = definition(&format!(
            r#"{{"field":{{"name":"F","fieldType":{{"id":"enum[1]"}}}},"defaultValues":{raw}}}"#
        ));
        assert_eq!(d.defaults.join(","), want, "{raw}");
    }
}

#[test]
fn given_each_field_type_it_sends_the_types_own_value() {
    let bundle = ["Bug", "In Progress"];
    for (field_type, raw, want) in [
        (
            "state[1]",
            "in progress",
            r#"{"$type":"StateIssueCustomField","name":"F","value":{"name":"In Progress"}}"#,
        ),
        (
            "enum[*]",
            "Bug, in progress",
            r#"{"$type":"MultiEnumIssueCustomField","name":"F","value":[{"name":"Bug"},{"name":"In Progress"}]}"#,
        ),
        (
            "build[1]",
            "Bug",
            r#"{"$type":"SingleBuildIssueCustomField","name":"F","value":{"name":"Bug"}}"#,
        ),
        (
            "date",
            "2026-10-07",
            r#"{"$type":"DateIssueCustomField","name":"F","value":1791374400000}"#,
        ),
        (
            "date and time",
            "2026-10-07T14:00",
            r#"{"$type":"SimpleIssueCustomField","name":"F","value":1791374400000}"#,
        ),
        (
            "integer",
            "-5",
            r#"{"$type":"SimpleIssueCustomField","name":"F","value":-5}"#,
        ),
        (
            "float",
            "2.5",
            r#"{"$type":"SimpleIssueCustomField","name":"F","value":2.5}"#,
        ),
        (
            "string",
            "42",
            r#"{"$type":"SimpleIssueCustomField","name":"F","value":"42"}"#,
        ),
        (
            "text",
            "a <b>",
            r#"{"$type":"TextIssueCustomField","name":"F","value":{"text":"a \u003cb\u003e"}}"#,
        ),
        (
            "enum[1]",
            " ",
            r#"{"$type":"SingleEnumIssueCustomField","name":"F","value":null}"#,
        ),
        (
            "ownedField[*]",
            "",
            r#"{"$type":"MultiOwnedIssueCustomField","name":"F","value":[]}"#,
        ),
        ("period", "1w 2d 4h", "F 1w2d4h"),
        (
            "period",
            "",
            r#"{"$type":"PeriodIssueCustomField","name":"F","value":null}"#,
        ),
    ] {
        assert_eq!(sent(&field("F", field_type, &bundle), raw), want);
    }
    let mut one = users(&[("jroe", "", "")]);
    assert_eq!(values(&one, "me"), ["jdoe"]);
    assert_eq!(values(&one, "JROE"), ["jroe"]);
    one.users = None;
    assert_eq!(values(&one, r"a\,b, c"), ["a,b", "c"]);
}

#[test]
fn given_a_field_it_cannot_write_it_refuses() {
    let command = "use `ytrack issue command`";
    for field_type in ["hologram[1]", "state[*]", "date[*]", "period[*]"] {
        refused(&field("F", field_type, &["Open"]), "Open", command);
    }
    let mut priority = field("Priority", "enum[1]", &["Major", "Minor"]);
    refused(
        &priority,
        "Huge",
        "invalid value \"Huge\" for field \"Priority\"; valid values:\n  Major\n  Minor",
    );
    priority.can_be_empty = false;
    let why = "field \"Priority\" cannot be empty in this project";
    assert_eq!(sent(&priority, " "), why);
    // An empty bundle refuses a value; one that was not sent leaves it to YouTrack.
    for field_type in ["version[*]", "build[1]"] {
        refused(
            &field("Fix versions", field_type, &[]),
            "1.0",
            "has no values yet",
        );
    }
    let unread = r#"{"field":{"name":"F","fieldType":{"id":"version[1]"}}}"#;
    assert_eq!(values(&definition(unread), "1.0"), ["1.0"]);
}

#[test]
fn given_a_group_field_it_takes_only_the_groups_listed() {
    let d = definition(
        r#"{"canBeEmpty":true,"field":{"name":"Team","fieldType":{"id":"group[*]"}},"bundle":{"groups":[{"name":"Developers"},{"name":"QA"}]}}"#,
    );
    assert_eq!(values(&d, "qa,developers"), ["QA", "Developers"]);
    refused(&d, "Ops", "valid values:\n  Developers\n  QA");
    let blind = r#"{"canBeEmpty":true,"field":{"name":"Team","fieldType":{"id":"group[1]"}}}"#;
    refused(&definition(blind), "QA", "use `ytrack issue command`");
}

#[test]
fn given_many_valid_values_the_error_lists_the_first_20() {
    let logins: Vec<String> = (0..30).map(|i| format!("user{i:02}")).collect();
    let all: Vec<(&str, &str, &str)> = logins.iter().map(|l| (l.as_str(), "", "")).collect();
    let why = write(&users(&all), "nobody").0.unwrap_err();
    assert!(why.ends_with("\n  user18\n  … and 11 more"), "{why}");
}

#[test]
fn given_times_it_reads_them_as_go() {
    let utc = TimeZone::UTC;
    let at = |s: &str| date_time_ms(s, &utc);
    for (s, ms) in [
        ("2026-10-07T9:00:00Z", 1_791_363_600_000),
        ("2026-10-07T09:00:00,5Z", 1_791_363_600_500),
        ("2026-10-07T09:00:00+24:00", 1_791_277_200_000),
        ("2026-10-07T09:00:00+23:60", 1_791_277_200_000),
        ("0000-01-01T00:00:00Z", -62_167_219_200_000),
        ("2026-10-07   9:00", 1_791_363_600_000),
        ("9999-12-31T02:45", 253_402_224_300_000),
    ] {
        assert_eq!(at(s), Some(ms), "{s}");
    }
    for bad in [
        "2026-10-07T09:00:00+25:00",
        "2026-10-07T09:00:00z",
        "2026-10-07T09:00:60Z",
        "2026-10-07T09:00:00.Z",
        "2026-10-07T09:00:00",
        "2026-10-0714:30",
        "2026-10-07 9:5",
        "2026-10-07T24:00",
        "2026-02-30T10:00",
        "noon",
        "2026-10-0é",
    ] {
        assert_eq!(at(bad), None, "{bad}");
    }
    let berlin = TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
    // Skipped on 2026-03-29, repeated on 2026-10-25: what Go's time.Date picks.
    assert_eq!(
        date_time_ms("2026-03-29T02:30", &berlin),
        Some(1_774_747_800_000)
    );
    assert_eq!(
        date_time_ms("2026-10-25T02:30", &berlin),
        Some(1_792_891_800_000)
    );
}

#[test]
fn given_floats_it_reads_and_writes_them_as_go() {
    for (s, want) in [
        ("1_000", "1000"),
        (".5", "0.5"),
        ("5.", "5"),
        ("1e-7", "1e-7"),
        ("1e21", "1e+21"),
        ("123456789012345678901234", "1.2345678901234569e+23"),
        ("-0", "-0"),
        ("1E5", "100000"),
        ("2154523313681200.25", "2154523313681200.2"),
        ("5e-324", "5e-324"),
        ("9007199254740993", "9007199254740992"),
        ("0x1p4", "16"),
        ("-0X1.8P+1", "-3"),
        ("0x_1_0.8p-0", "16.5"),
        ("0x.fp0", "0.9375"),
        ("0x1p-9999999999999999999999", "0"),
        (
            "0x1.00000000000008000000000000000001p0",
            "1.0000000000000002",
        ),
        ("0x100000000000000000000p0", "1.2089258196146292e+24"),
        ("nan", "json: unsupported value: NaN"),
        ("-inf", "json: unsupported value: -Inf"),
        ("+Infinity", "json: unsupported value: +Inf"),
    ] {
        let mut out = String::new();
        let done = push_float(&mut out, float(s).unwrap());
        assert_eq!(done.err().unwrap_or(out), want, "{s}");
    }
    for bad in [
        "+nan",
        "1e400",
        "1__0",
        "_1",
        "1_",
        "1_.5",
        "e",
        ".",
        "",
        "infinit",
        "0x1",
        "0x",
        "0xp1",
        "0x1p",
        "0x1p1.5",
        "0x1__0p1",
        "0x1_p1",
        "0x1p99999",
        "0x1.1.1p1",
        "0xg.p1",
        "0x1p+",
    ] {
        assert!(float(bad).is_none(), "{bad}");
    }
}

#[test]
fn given_a_duration_it_wants_a_unit_after_every_number() {
    assert_eq!(period("1 w 2D\t30 m").as_deref(), Some("1w2D30m"));
    for bad in ["two weeks", "1", "1w 2", "1 2d", "w", "1y", "1.5h", ""] {
        assert!(period(bad).is_none(), "{bad}");
    }
}

#[test]
fn given_field_names_it_resolves_only_a_single_match() {
    let names = [
        "Priority",
        "priority",
        "Fix versions",
        "Assignees",
        "Due Date",
        "Story points",
        "Category",
    ];
    let defs: Vec<Definition> = names.iter().map(|n| field(n, "string", &[])).collect();
    for (typed, want, note) in [
        ("priority", "priority", ""),
        ("FIX VERSIONS", "Fix versions", ""),
        (
            "Assignee",
            "Assignees",
            "using field \"Assignees\" for \"Assignee\"",
        ),
        (
            "Categories",
            "Category",
            "using field \"Category\" for \"Categories\"",
        ),
        (
            "due_date",
            "Due Date",
            "using field \"Due Date\" for \"due_date\"",
        ),
        (
            "story-point",
            "Story points",
            "using field \"Story points\" for \"story-point\"",
        ),
    ] {
        match resolve_field(&defs, typed, "APP") {
            Ok((i, said)) => assert_eq!((names[i], said.as_str()), (want, note)),
            Err(unknown) => panic!("{typed}: {}", unknown.msg),
        }
    }
    let why = |defs: &[Definition], typed: &str| match resolve_field(defs, typed, "APP") {
        Ok((i, _)) => panic!("{typed}: field {i}"),
        Err(unknown) => unknown,
    };
    for (typed, want) in [
        (
            "Asignees",
            "project APP has no custom field \"Asignees\"; did you mean \"Assignees\"? (",
        ),
        (
            "Severity",
            "project APP has no custom field \"Severity\" (`ytrack project fields APP` shows their types and values); its fields:\n  Priority\n",
        ),
        ("PRIORITY", "did you mean \"Priority\" or \"priority\"?"),
    ] {
        let msg = why(&defs, typed).msg;
        assert!(msg.contains(want), "{msg}");
    }
    let near: Vec<Definition> = ["Tag", "Tags", "Tab", "Tan", "Tap"]
        .iter()
        .map(|n| field(n, "string", &[]))
        .collect();
    assert_eq!(why(&near, "Tax").suggest, ["Tag", "Tab", "Tan"]);
}

#[test]
fn given_part_of_a_value_it_writes_it_only_at_a_word_boundary() {
    let sprint = field(
        "Iteration",
        "version[*]",
        &[
            "Nov 16 – 29, 2026",
            "Nov 30 – Dec 13, 2026",
            "Backlog",
            "!Old sprint",
        ],
    );
    let sprints = field(
        "Sprint",
        "version[*]",
        &["Sprint 1, 2026", "!Sprint 1, 2025"],
    );
    let releases = field(
        "Fix versions",
        "version[*]",
        &[
            "2.1.5",
            "Fixed (QA)",
            "Release 1/hotfix",
            "In Progress",
            "Sprint 1, 2026",
        ],
    );
    let loose = field(
        "Fix versions",
        "version[*]",
        &[
            "v1-rc",
            "2.1 – 2.2",
            "Fixed-(QA)",
            "Release 1-/hotfix",
            "v2 beta",
        ],
    );
    let tight = field(
        "Fix versions",
        "version[*]",
        &[
            "2.1—2.2",
            "Fixed,(QA)",
            "3.0, 2026",
            "Nov 30 – Dec 13, 2026",
            "In Progress",
            "Sprint 1 , 2026",
        ],
    );
    let prio = field("Priority", "enum[1]", &["Major", "Critical", "Minor"]);
    let december = "Nov 30 – Dec 13, 2026";
    for (d, raw, want, noted) in [
        (&sprint, "Nov 30 – Dec 13", vec![december], 1),
        (&sprint, "Nov 30 -  Dec 13, 2026", vec![december], 1),
        (&sprint, "Backlog", vec!["Backlog"], 0),
        (
            &sprint,
            "Nov 30 - Dec 13, 2026,backlog",
            vec![december, "Backlog"],
            1,
        ),
        (
            &sprint,
            "nov 16 – 29, 2026, Nov 30 – Dec 13, 2026,Backlog",
            vec!["Nov 16 – 29, 2026", december, "Backlog"],
            0,
        ),
        (
            &sprint,
            r"Backlog,Nov 30 – Dec 13\, 2026",
            vec!["Backlog", december],
            0,
        ),
        (&sprints, "Sprint 1, 2026", vec!["Sprint 1, 2026"], 0),
        (&releases, "In", vec!["In Progress"], 1),
        (&releases, "Sprint 1", vec!["Sprint 1, 2026"], 1),
        (&tight, "Nov 30 – Dec 13", vec![december], 1),
        (&tight, "In", vec!["In Progress"], 1),
        (&tight, "3.0", vec!["3.0, 2026"], 1),
        (&tight, "Sprint 1", vec!["Sprint 1 , 2026"], 1),
    ] {
        assert_eq!(values(d, raw), want, "{raw}");
        assert_eq!(write(d, raw).1.len(), noted, "{raw}");
    }
    assert_eq!(
        write(&sprint, "Nov 30 – Dec 13").1,
        ["using \"Nov 30 – Dec 13, 2026\" for \"Nov 30 – Dec 13\" in field \"Iteration\""]
    );
    for (d, raw, want) in [
        (
            &sprint,
            "Nov",
            "\"Nov\" matches more than one value; did you mean \"Nov 16 – 29, 2026\" or \"Nov 30 – Dec 13, 2026\"?",
        ),
        (
            &sprint,
            "Nov 3",
            "invalid value \"Nov 3\" for field \"Iteration\"; did you mean \"Nov 30 – Dec 13, 2026\"? valid values:",
        ),
        (
            &prio,
            "crit",
            "invalid value \"crit\" for field \"Priority\"; did you mean \"Critical\"? valid values:",
        ),
        (&prio, "Majr", "did you mean \"Major\"?"),
        (
            &sprint,
            "old sprint",
            "invalid value \"old sprint\" for field \"Iteration\": it is archived",
        ),
        (
            &sprints,
            "Sprint 1, 2025",
            "invalid value \"Sprint 1, 2025\" for field \"Sprint\": it is archived",
        ),
        (
            &sprints,
            "Sprint 1",
            "\"Sprint 1\" matches more than one value (\"Sprint 1, 2025\" is archived); did you mean \"Sprint 1, 2026\" or \"Sprint 1, 2025\"?",
        ),
        (&releases, "2.1", "did you mean \"2.1.5\"?"),
        (&releases, "Release 1", "did you mean \"Release 1/hotfix\"?"),
        (&releases, "Fixed", "did you mean \"Fixed (QA)\"?"),
        (&loose, "v1", "did you mean \"v1-rc\"?"),
        (&loose, "2.1", "did you mean \"2.1 – 2.2\"?"),
        (&tight, "2.1", "did you mean \"2.1—2.2\"?"),
        (&loose, "v2", "did you mean \"v2 beta\"?"),
        (&loose, "Fixed", "did you mean \"Fixed-(QA)\"?"),
        (&tight, "Fixed", "did you mean \"Fixed,(QA)\"?"),
        (&loose, "Release 1", "did you mean \"Release 1-/hotfix\"?"),
    ] {
        refused(d, raw, want);
    }
}

#[test]
fn given_commas_it_joins_only_what_one_value_is_called() {
    let many = field(
        "Fix versions",
        "version[*]",
        &[
            "A",
            "B",
            "A, B",
            "Q3",
            "2026",
            "Q3, 2026",
            "1.0",
            "1.0, 2026",
            "C,D",
        ],
    );
    for (raw, want) in [
        ("A,B", vec!["A", "B"]),
        ("Q3,2026", vec!["Q3", "2026"]),
        ("1.0,2026", vec!["1.0", "2026"]),
        ("A, B", vec!["A, B"]),
        ("Q3 , 2026", vec!["Q3, 2026"]),
        ("Q3 ,2026", vec!["Q3", "2026"]),
        ("A, B,Q3,1.0, 2026", vec!["A, B", "Q3", "1.0, 2026"]),
        (r"C\,D", vec!["C,D"]),
        (",A,,", vec!["A"]),
    ] {
        assert_eq!(values(&many, raw), want, "{raw}");
    }
    refused(&many, "C,D", "invalid value \"C\"");
    let one = field("Release", "version[1]", &["A, B", "Q3, 2026"]);
    refused(&one, "A,B", "did you mean \"A, B\"?");
    refused(&one, "Q3,2026", "did you mean \"Q3, 2026\"?");
}

#[test]
fn given_values_that_differ_by_case_it_names_both() {
    let d = field("State", "state[1]", &["Done", "done"]);
    refused(&d, "DONE", "did you mean \"Done\" or \"done\"?");
    assert_eq!(values(&d, "done"), ["done"]);
}

#[test]
fn given_users_it_takes_a_login_an_email_or_a_full_name() {
    let d = users(&[
        ("jdoe", "Jane Doe", "jane@example.com"),
        ("jane", "Jane Smith", ""),
        ("akim", "Alex Kim", ""),
        ("akim2", "Alex  Kim", ""),
    ]);
    let noted = "using login \"jdoe\" for \"Jane Doe\" in field \"Assignees\"";
    assert_eq!(values(&d, "jane@EXAMPLE.com"), ["jdoe"]);
    assert_eq!(values(&d, "jane smith, akim"), ["jane", "akim"]);
    assert_eq!(
        (values(&d, "jane"), write(&d, "jane").1),
        (vec!["jane".into()], vec![])
    );
    assert_eq!(
        (values(&d, "Jane Doe"), write(&d, "Jane Doe").1),
        (vec!["jdoe".into()], vec![noted.into()])
    );
    refused(
        &d,
        "alex kim",
        "\"alex kim\" matches more than one user; did you mean \"akim\" or \"akim2\"?",
    );
    refused(&d, "Smith", "did you mean \"jane\"?");
}

#[test]
fn given_a_full_name_with_a_comma_it_never_guesses_between_it_and_logins() {
    let plain = users(&[("dzed", "Doe, Zed", ""), ("akim", "Alex Kim", "")]);
    for raw in ["Doe, Zed, akim", "Doe,Zed,akim", "Doe ,Zed, akim"] {
        assert_eq!(values(&plain, raw), ["dzed", "akim"], "{raw}");
    }
    let clash = users(&[("dzed", "Doe, Zed", ""), ("doe", "", ""), ("zed", "", "")]);
    for raw in ["Doe, Zed", "Doe,Zed"] {
        let want = format!(
            r#"invalid value "{raw}" for field "Assignees": "{raw}" is a full name and also a list of logins; write doe,zed for the logins, or the comma in the name as \,; did you mean "dzed", "doe" or "zed"?"#
        );
        assert_eq!(sent(&clash, raw), want);
    }
    assert_eq!(values(&clash, r"Doe\, Zed"), ["dzed"]);
    let owner = users(&[("bob", "Smith, Bob", ""), ("smith", "", "")]);
    refused(&owner, "Smith, Bob", "did you mean \"bob\" or \"smith\"?");
    let case = users(&[("Zed", "Doe, Zed", ""), ("doe", "", ""), ("zed", "", "")]);
    refused(
        &case,
        "Doe, zed",
        "did you mean \"Zed\", \"doe\" or \"zed\"?",
    );
    let exact = users(&[("ab", "A, B", ""), ("a", "", ""), ("b", "", "")]);
    assert_eq!(values(&exact, "a,b"), ["a", "b"]);
    assert_eq!(values(&exact, r"A\, B"), ["ab"]);
    for raw in ["A, B", "A,B", "a, b"] {
        refused(&exact, raw, "is a full name and also a list of logins");
    }
    let mut one = plain;
    (one.multi, one.field_type) = (false, "user[1]".into());
    assert_eq!(values(&one, "Doe,Zed"), ["dzed"]);
}

/// A State field as a Spanish instance sends it.
const SPANISH: &str = r#"{"field":{"name":"State","localizedName":"Estado","fieldType":{"id":"state[1]"}},"bundle":{"values":[
    {"name":"Open","localizedName":"Abierto"},{"name":"In Progress","localizedName":"En curso"},
    {"name":"Fixed","localizedName":"Solucionado"},{"name":"Obsolete","localizedName":"Obsoleto","archived":true},
    {"name":"Normal","localizedName":null}]}}"#;

#[test]
fn given_localized_names_it_writes_the_own_ones_and_says_so() {
    let state = definition(SPANISH);
    for (raw, want, note) in [
        (
            "En curso",
            "In Progress",
            "using \"In Progress\" for \"En curso\" in field \"State\" (its name in the instance's language)",
        ),
        (
            "solucionado",
            "Fixed",
            "using \"Fixed\" for \"solucionado\" in field \"State\" (its name in the instance's language)",
        ),
        ("Normal", "Normal", ""),
    ] {
        assert_eq!(values(&state, raw), [want]);
        assert_eq!(write(&state, raw).1.join(""), note);
    }
    refused(&state, "Obsoleto", "it is archived");
    let clash = definition(
        r#"{"field":{"name":"Type","fieldType":{"id":"enum[1]"}},"bundle":{"values":[{"name":"Bug","localizedName":"Error"},{"name":"Error"}]}}"#,
    );
    refused(
        &clash,
        "Error",
        "\"Error\" names more than one value: \"Bug\" (shown as \"Error\") and \"Error\"; ytrack does not guess; did you mean \"Bug\" or \"Error\"?",
    );

    let resolve = |defs: &[Definition], name: &str| {
        resolve_field(defs, name, "APP")
            .map(|(i, note)| format!("{i} {note}"))
            .unwrap_or_else(|unknown| unknown.msg)
    };
    let mut defs = vec![state, field("Priority", "enum[1]", &[])];
    assert_eq!(
        resolve(&defs, "ESTADO"),
        "0 using field \"State\" for \"ESTADO\" (its name in the instance's language)"
    );
    assert_eq!(resolve(&defs, "State"), "0 ");
    defs.push(field("Estado", "string", &[]));
    assert_eq!(
        resolve(&defs, "Estado"),
        "\"Estado\" names more than one field: \"State\" (shown as \"Estado\") and \"Estado\"; ytrack does not guess, so give the field's name (`ytrack project fields APP` shows them)"
    );
}

/// Whether a write of `how` counts as applied when `wire` holds `value` afterwards.
fn holds(how: How, wire: &str, value: &str, schedule: (i64, i64)) -> bool {
    let kind = if wire == "date and time" {
        r#""SimpleIssueCustomField","projectCustomField":{"field":{"fieldType":{"id":"date and time"}}}"#.into()
    } else {
        format!("{wire:?}")
    };
    let json = format!(r#"{{"name":"F","$type":{kind},"value":{value}}}"#);
    let read: crate::issue::model::WireField = serde_json::from_str(&json).unwrap();
    let schedule = Schedule {
        minutes_a_day: schedule.0,
        days_a_week: schedule.1,
    };
    let name = "F".to_string();
    Write { name, how }.applied(&read.decode(), schedule)
}

#[test]
fn given_a_field_read_back_it_tells_whether_the_write_took_effect() {
    const NOON: i64 = 1_792_497_600_000;
    const MINUTE: i64 = 60_000;
    let one = |item: Item| Value::One(item);
    let name = |s: &str| Item::Name(s.into());
    let login = |s: &str| Value::One(Item::Login(s.into()));
    let ab = || Value::Many(vec![name("A"), name("B")]);
    let text = || Value::One(Item::Text("Null config".into()));
    let date = || Value::One(Item::Int(NOON));
    let (single, multi) = ("SingleEnumIssueCustomField", "MultiEnumIssueCustomField");
    let (user, simple) = ("SingleUserIssueCustomField", "SimpleIssueCustomField");
    let (long, day) = ("TextIssueCustomField", "DateIssueCustomField");
    let at = |minutes: i64| (NOON + minutes * MINUTE).to_string();
    for (value, wire, read, want) in [
        (one(name("Task")), single, r#"{"name":"Task"}"#, true),
        (one(name("Task")), single, r#"{"name":"Bug"}"#, false),
        (ab(), multi, r#"[{"name":"B"},{"name":"a"}]"#, true),
        (ab(), multi, r#"[{"name":"A"}]"#, false),
        (
            login("JDoe"),
            user,
            r#"{"login":"jdoe","fullName":"John"}"#,
            true,
        ),
        (login("jdoe"), user, r#"{"login":"jroe"}"#, false),
        (one(Item::Int(5)), simple, "5", true),
        (one(Item::Int(5)), simple, "3", false),
        (one(Item::Float(1.5)), simple, "1.50", true),
        (text(), long, r#"{"text":"Null config"}"#, true),
        (text(), long, r#"{"text":"null config"}"#, false),
        (one(Item::Plain("abc".into())), simple, r#""abc""#, true),
        (date(), day, &at(0), true),
        (date(), day, &at(24 * 60), false),
        (date(), day, &at(-24 * 60), false),
        (date(), day, &at(13 * 60 + 59), true),
        (date(), day, &at(-14 * 60), true),
        (date(), day, &at(14 * 60 + 1), false),
        (date(), day, "null", false),
        (date(), "date and time", &at(0), true),
        (date(), "date and time", &at(1), false),
        (one(name("Task")), "HologramIssueCustomField", "7", true),
        (Value::Clear, single, "null", true),
        (Value::Clear, single, r#"{"name":"Bug"}"#, false),
        (Value::Many(vec![]), multi, "[]", true),
        (Value::Clear, user, "null", true),
        (Value::Clear, long, r#"{"text":""}"#, true),
        (Value::Clear, long, r#"{"text":null}"#, true),
        (Value::Clear, simple, r#""""#, true),
        (Value::Clear, simple, "null", true),
        (Value::Clear, simple, "5", false),
        (Value::Clear, day, "null", true),
        (Value::Clear, day, &at(0), false),
    ] {
        let shown = format!("{value:?} read back as {read}");
        assert_eq!(
            holds(How::Rest(wire, value), wire, read, (0, 0)),
            want,
            "{shown}"
        );
    }
}

#[test]
fn given_a_period_read_back_it_compares_it_under_the_work_schedule() {
    let six_hours = (360, 4);
    for (set, minutes, shown, schedule, want) in [
        ("1w2d", 3360, "1w 2d", (0, 0), true),
        ("90m", 90, "1h 30m", (0, 0), true),
        ("9h", 540, "1d 1h", (0, 0), true),
        ("5h", 180, "3h", (0, 0), false),
        ("10d", 4800, "2w", (0, 0), true),
        ("2d", 0, "0m", (0, 0), false),
        ("2d", 750, "1d 4h 30m", (0, 0), false),
        ("1d12h", 1200, "2d 4h", (0, 0), true),
        ("1d", 180, "3h", (0, 0), false),
        ("1w", 2880, "1w", (0, 0), true),
        ("1w", 2400, "5d", (0, 0), true),
        ("1w", 1440, "4d", six_hours, true),
        ("1w", 2880, "1w", six_hours, false),
        ("1w", 2400, "5d", (480, 6), false),
        ("10d", 4800, "2w", (480, 5), true),
        ("1w2d3h90m", 2430, "1w 2d 4h 30m", six_hours, true),
        ("5h", 180, "3h", six_hours, false),
        ("1w", 2400, "5d", (480, 0), true),
    ] {
        let read = format!(r#"{{"minutes":{minutes},"presentation":"{shown}"}}"#);
        let how = How::Period(set.into());
        let holds = holds(how, "PeriodIssueCustomField", &read, schedule);
        assert_eq!(holds, want, "{set} read back as {shown} under {schedule:?}");
    }
    for schedule in [(0, 0), six_hours] {
        let how = How::Period("1w".into());
        assert!(!holds(how, "PeriodIssueCustomField", "null", schedule));
    }
}
