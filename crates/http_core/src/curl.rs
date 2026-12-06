//! "Copy as curl": a single shell line that reproduces a [`PreparedRequest`].
//!
//! Values are single-quoted (`'` escaped as `'\''`), so a JSON body with double quotes survives.
//! This is meant for the user's clipboard, so it is **not** masked: it is the request they just
//! wrote.

use crate::client::PreparedRequest;

pub fn to_curl(request: &PreparedRequest) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(3 + request.headers.len());
    parts.push(format!("curl -X {}", request.method));
    parts.push(quote(&request.url));
    for (name, value) in &request.headers {
        parts.push("-H".to_string());
        parts.push(quote(&format!("{name}: {value}")));
    }
    if let Some(body) = &request.body
        && !body.is_empty()
    {
        parts.push("--data-raw".to_string());
        parts.push(quote(&String::from_utf8_lossy(body)));
    }
    parts.join(" ")
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
