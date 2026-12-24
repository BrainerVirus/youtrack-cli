//! Reading and writing YouTrack's JSON with Go's error messages.

use std::time::Instant;

use serde::de::{Deserialize, DeserializeOwned, Deserializer};

use crate::fault::{Fault, Result};
use crate::http::{Client, go_duration};
use crate::jq::{Escape, Json, Reader, quote};

/// A value where null means the default, as for Go.
pub fn or_default<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(
    d: D,
) -> std::result::Result<T, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

/// Says more around a fault, which keeps its kind and so its exit code.
pub fn wrap(f: Fault, around: impl Fn(&str) -> String) -> Fault {
    match f {
        Fault::Usage { msg, suggest } => Fault::Usage {
            msg: around(&msg),
            suggest,
        },
        Fault::Auth(msg) => Fault::Auth(around(&msg)),
        Fault::Api { status, code, msg } => Fault::Api {
            status,
            code,
            msg: around(&msg),
        },
        Fault::Other(msg) => Fault::Other(around(&msg)),
        f => f,
    }
}

/// Decodes the first JSON value of a response. `go` is the Go type it is read into: a list when it
/// starts with "[]", else an object.
pub fn decode<'a, T: Deserialize<'a>>(path: &str, body: &'a [u8], go: &str) -> Result<T> {
    let (want, empty): (_, &'static [u8]) = if go.starts_with("[]") {
        (b'[', b"[]")
    } else {
        (b'{', b"{}")
    };
    let mut text = Reader::new(body);
    let first = text.peek();
    // serde would also read an object from a list.
    let mut why = String::new();
    if first == Some(want) {
        match T::deserialize(&mut serde_json::Deserializer::from_slice(body)) {
            Ok(v) => return Ok(v),
            Err(e) => why = e.to_string(),
        }
    }
    let kind = match text.value(0) {
        Err(_) if first.is_none() => Err("EOF".into()),
        Err(e) if e == "unexpected end of JSON input" => Err("unexpected EOF".into()),
        Err(e) => Err(e),
        Ok(_) if first == Some(want) => Err(why),
        Ok(Json::Null) => match serde_json::from_slice(empty) {
            Ok(v) => return Ok(v),
            Err(e) => Err(e.to_string()),
        },
        Ok(Json::Bool(_)) => Ok("bool"),
        Ok(Json::Num(_)) => Ok("number"),
        Ok(Json::Str(_)) => Ok("string"),
        Ok(Json::Arr(_)) => Ok("array"),
        Ok(Json::Obj(_)) => Ok("object"),
    };
    let why = kind.map_or_else(
        |e| e,
        |kind| format!("json: cannot unmarshal {kind} into Go value of type {go}"),
    );
    Err(Fault::Other(format!("decoding {path} response: {why}")))
}

/// The body of a successful answer to `method path`.
pub fn fetch(c: &Client, method: &str, path: &str, body: Option<&str>) -> Result<Vec<u8>> {
    c.call(method, path, body).map_err(|f| match f {
        // Go names the whole path when the body breaks off.
        Fault::Other(msg) => {
            let short = path.split('?').next().unwrap_or_default();
            let cut = msg.strip_prefix(&format!("decoding {short} response: "));
            Fault::Other(cut.map_or_else(
                || msg.clone(),
                |why| format!("decoding {path} response: {why}"),
            ))
        }
        f => f,
    })
}

pub fn get<T: DeserializeOwned>(c: &Client, path: &str, go: &str) -> Result<T> {
    decode(path, &fetch(c, "GET", path, None)?, go)
}

/// Sends a change whose answer does not matter beyond its status.
pub fn send(c: &Client, method: &str, path: &str, body: Option<&str>) -> Result<()> {
    let mut headers = vec![];
    if body.is_some() {
        headers.push(("Content-Type".into(), "application/json".into()));
    }
    c.check(&c.send(method, path, &headers, body.map(str::as_bytes))?)
}

/// Every item of a $skip/$top collection. `base` ends in the fields= projection. A server may cap
/// $top, so a short first page does not end the walk.
pub fn pages<T: DeserializeOwned>(c: &Client, base: &str, go: &str) -> Result<Vec<T>> {
    const TOP: usize = 100;
    let (started, mut all, mut cap) = (Instant::now(), vec![], None);
    loop {
        if started.elapsed() > c.timeout * 10 {
            let after = go_duration(c.timeout * 10);
            return Err(Fault::Other(format!(
                "paginated request stopped after {after} (10 times the request timeout)"
            )));
        }
        let path = format!("{base}&$skip={}&$top={TOP}", all.len());
        let page: Vec<T> = get(c, &path, go)?;
        let n = page.len();
        all.extend(page);
        if n == 0 || cap.is_some_and(|cap| n < cap) {
            return Ok(all);
        }
        cap.get_or_insert(TOP.min(n));
    }
}

/// Appends a string as Go's json.Marshal writes it in a request.
pub fn push_str(out: &mut String, s: &str) {
    quote(out, s, Escape::Html);
}

/// `s` as Go's json.Marshal writes it.
pub fn json_text(s: &str) -> String {
    let mut out = String::new();
    push_str(&mut out, s);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize, Debug)]
    struct Doc {
        #[serde(default, deserialize_with = "or_default")]
        a: i64,
    }

    #[test]
    fn given_an_answer_of_another_shape_it_says_what_go_says() {
        let object = |body: &str| {
            decode::<Doc>("/p", body.as_bytes(), "x.Doc")
                .map(|d| d.a)
                .map_err(|f| f.message().to_string())
        };
        assert_eq!(object("{\"a\":2} trailing"), Ok(2));
        assert_eq!(object("null"), Ok(0));
        assert_eq!(object("{\"a\":null}"), Ok(0));
        for (body, why) in [
            (" ", "EOF"),
            ("{\"a\":", "unexpected EOF"),
            (
                "<html>",
                "invalid character '<' looking for beginning of value",
            ),
            (
                "[]",
                "json: cannot unmarshal array into Go value of type x.Doc",
            ),
            (
                "5",
                "json: cannot unmarshal number into Go value of type x.Doc",
            ),
        ] {
            assert_eq!(object(body), Err(format!("decoding /p response: {why}")));
        }
        let list = decode::<Vec<Doc>>("/p", b"{}", "[]x.Doc").unwrap_err();
        assert!(
            list.message()
                .ends_with("object into Go value of type []x.Doc")
        );
        assert!(
            decode::<Vec<Doc>>("/p", b"null", "[]x.Doc")
                .unwrap()
                .is_empty()
        );
    }
}
