//! The `r/` paths of the simulated probe server: a URL that says how the server answers it, as in
//! `tools/swbtools/probe_echo.py` (which describes the keys).

use swb_net::{Method, Request};

/// The prefix of the paths, relative to the case folder.
pub(crate) const PREFIX: &str = "r/";

/// What the server sends.
pub(crate) struct Answer {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: String,
    pub(crate) delay_ms: u64,
    /// The connection breaks at the end of the body.
    pub(crate) cut: bool,
}

fn header(text: &str) -> (String, String) {
    let (name, value) = text.split_once(':').unwrap_or((text, ""));
    (name.trim().to_owned(), value.trim().to_owned())
}

/// True if the condition of `request` fits the response `headers`.
pub(crate) fn is_confirmed(headers: &[(String, String)], request: &Request) -> bool {
    let value = |name: &str| {
        let header = headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name));
        header.map(|(_, v)| v.as_str())
    };
    match request.headers.get("if-none-match") {
        Some(tag) => value("etag") == Some(tag),
        None => request
            .headers
            .get("if-modified-since")
            .is_some_and(|since| value("last-modified") == Some(since)),
    }
}

/// The answer to `request`, the request number `count` of its path.
pub(crate) fn answer(request: &Request, count: usize) -> Answer {
    let pairs: Vec<(String, String)> = request
        .url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let all = |key: &str| -> Vec<(String, String)> {
        let of_key = pairs.iter().filter(|(k, _)| k == key);
        of_key.map(|(_, v)| header(v)).collect()
    };
    let given = |key: &str| {
        let pair = pairs.iter().rev().find(|(k, _)| k == key);
        pair.map(|(_, v)| v.as_str())
    };
    let number = |key: &str| given(key).and_then(|v| v.parse::<u64>().ok());
    let headers = all("h");
    let reads = matches!(request.method, Method::Get | Method::Head);
    let other = |key: &str| number(key).filter(|_| !reads);
    let delay_ms = other("dm").or_else(|| number("d")).unwrap_or(0);
    if reads && is_confirmed(&headers, request) {
        let mut confirming = all("n");
        if confirming.is_empty() {
            confirming = headers;
            confirming.retain(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
        }
        return Answer {
            status: 304,
            headers: confirming,
            body: String::new(),
            delay_ms,
            cut: false,
        };
    }
    let status = other("m").or_else(|| number("s")).unwrap_or(200);
    Answer {
        status: u16::try_from(status).unwrap_or(200),
        headers,
        body: given("b").unwrap_or("$N").replace("$N", &count.to_string()),
        delay_ms,
        cut: given("cut") == Some("1"),
    }
}
