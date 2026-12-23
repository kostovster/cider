use std::borrow::Cow;

use base64ct::{Base64, Encoding as _};
use cider_common::config::SECRET_DISPLAY;
use reqwest::Request;
use reqwest::header::{COOKIE, HeaderMap};
use serde_json::Value;
use url::{Url, form_urlencoded};

use super::MAX_UPSTREAM_BODY_BYTES;

const CREDENTIAL_NAME_MARKERS: &[&str] = &[
    "auth", "cookie", "key", "pass", "secret", "session", "token",
];
// A flag or preference (`bb_ssl=1`, `theme=dark`) would otherwise strike every occurrence of its value from the body; an opaque session value under an unmarked name (`PHPSESSID`, `remember_web_…`) runs far longer.
const MIN_UNNAMED_COOKIE_CREDENTIAL_BYTES: usize = 8;
const BASIC_SCHEME: &str = "Basic";
const BASIC_LOGIN_SEPARATOR: char = ':';
const TOKEN68_PUNCTUATION: &[u8] = b"-._~+/";

#[derive(Clone)]
pub enum SentCredentials {
    Known(Vec<String>),
    Unknown,
}

impl SentCredentials {
    pub fn of(request: &Request) -> Self {
        match request.body().map(reqwest::Body::as_bytes) {
            Some(None) => Self::Unknown,
            body => Self::Known(renderings(
                header_credentials(request.headers())
                    .into_iter()
                    .chain(named_credentials(request.url().query_pairs()))
                    .chain(raw_query_credentials(request.url()))
                    .chain(body.flatten().map(body_credentials).unwrap_or_default())
                    .collect(),
            )),
        }
    }
}

// A buffer that reached the cap also drops what no whole needle covers of its last (longest needle − 1) bytes: a needle the cap cut can only sit there.
pub fn strike(buf: &[u8], needles: &[String]) -> String {
    let mut covered = vec![false; buf.len()];
    for needle in needles.iter().map(String::as_bytes) {
        for start in 0..buf.len().saturating_sub(needle.len().saturating_sub(1)) {
            if buf[start..].starts_with(needle) {
                covered[start..start + needle.len()].fill(true);
            }
        }
    }
    let kept = if buf.len() >= MAX_UPSTREAM_BODY_BYTES {
        let longest = needles.first().map_or(0, String::len);
        buf.len().saturating_sub(longest.saturating_sub(1))
    } else {
        buf.len()
    };
    let mut out = Vec::with_capacity(buf.len());
    for (at, &byte) in buf.iter().enumerate() {
        if covered[at] {
            if at == 0 || !covered[at - 1] {
                out.extend_from_slice(SECRET_DISPLAY.as_bytes());
            }
        } else if at < kept {
            out.push(byte);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_credential_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    CREDENTIAL_NAME_MARKERS
        .iter()
        .any(|marker| name.contains(marker))
}

fn header_credentials(headers: &HeaderMap) -> Vec<String> {
    headers
        .iter()
        .filter(|(name, value)| value.is_sensitive() || is_credential_name(name.as_str()))
        .flat_map(|(name, value)| {
            let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
            let parts = if *name == COOKIE {
                cookie_credentials(&value)
            } else {
                value
                    .split_once(' ')
                    .map(|(scheme, credential)| {
                        let credential = credential.trim();
                        basic_login(scheme, credential)
                            .into_iter()
                            .chain(auth_param_credentials(credential))
                            .chain([credential.to_owned()])
                            .collect()
                    })
                    .unwrap_or_default()
            };
            parts.into_iter().chain([value])
        })
        .collect()
}

fn auth_param_credentials(credential: &str) -> Vec<String> {
    // A token68's `=` padding is no separator: split there, it yields `=`.
    if is_token68(credential) {
        return Vec::new();
    }
    credential
        .split(',')
        .filter_map(|param| param.split_once('='))
        .filter(|(name, _)| is_credential_name(name.trim()))
        .filter_map(|(_, value)| {
            let value = value.trim();
            let value = if value.starts_with('"') {
                value.strip_prefix('"')?.strip_suffix('"')?.trim()
            } else {
                value
            };
            (!value.is_empty()).then(|| value.to_owned())
        })
        .collect()
}

fn is_token68(credential: &str) -> bool {
    let token = credential.trim_end_matches('=');
    !token.is_empty()
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || TOKEN68_PUNCTUATION.contains(&byte))
}

fn basic_login(scheme: &str, credential: &str) -> Vec<String> {
    if scheme.eq_ignore_ascii_case(BASIC_SCHEME) {
        Base64::decode_vec(credential)
            .ok()
            .and_then(|login| String::from_utf8(login).ok())
            .and_then(|login| {
                login
                    .split_once(BASIC_LOGIN_SEPARATOR)
                    .map(|(username, password)| vec![username.to_owned(), password.to_owned()])
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    }
}

fn cookie_credentials(cookies: &str) -> Vec<String> {
    cookies
        .split(';')
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (name.trim(), value.trim()))
        .filter(|(name, value)| {
            is_credential_name(name) || value.len() >= MIN_UNNAMED_COOKIE_CREDENTIAL_BYTES
        })
        .map(|(_, value)| value.to_owned())
        .collect()
}

fn named_credentials<'a, I>(pairs: I) -> impl Iterator<Item = String> + use<'a, I>
where
    I: Iterator<Item = (Cow<'a, str>, Cow<'a, str>)>,
{
    pairs
        .filter(|(name, _)| is_credential_name(name))
        .map(|(_, value)| value.into_owned())
}

// Credential query values exactly as the URL carries them, which an echo of the request line repeats undecoded.
fn raw_query_credentials(url: &Url) -> impl Iterator<Item = String> + use<'_> {
    url.query()
        .into_iter()
        .flat_map(|query| query.split('&'))
        .filter_map(|pair| pair.split_once('='))
        .filter(|(name, _)| is_credential_name(name))
        .map(|(_, value)| value.to_owned())
}

fn body_credentials(bytes: &[u8]) -> Vec<String> {
    serde_json::from_slice::<Value>(bytes).map_or_else(
        |_| named_credentials(form_urlencoded::parse(bytes)).collect(),
        |json| json_credentials(json, false),
    )
}

fn json_credentials(json: Value, under_credential: bool) -> Vec<String> {
    match json {
        Value::Object(fields) => fields
            .into_iter()
            .flat_map(|(name, field)| {
                json_credentials(field, under_credential || is_credential_name(&name))
            })
            .collect(),
        Value::Array(items) => items
            .into_iter()
            .flat_map(|item| json_credentials(item, under_credential))
            .collect(),
        Value::String(value) if under_credential => vec![value],
        Value::Number(value) if under_credential => vec![value.to_string()],
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Vec::new(),
    }
}

fn renderings(values: Vec<String>) -> Vec<String> {
    let mut needles: Vec<String> = values
        .into_iter()
        .filter(|value| !value.is_empty())
        .flat_map(|value| {
            let form: String = form_urlencoded::byte_serialize(value.as_bytes()).collect();
            let percent = form.replace('+', "%20");
            let json = serde_json::to_string(value.as_str()).ok().and_then(|json| {
                json.strip_prefix('"')
                    .and_then(|quoted| quoted.strip_suffix('"'))
                    .map(str::to_owned)
            });
            [Some(value), Some(form), Some(percent), json]
        })
        .flatten()
        .collect();
    needles.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    needles.dedup();
    needles
}

#[cfg(test)]
mod test;
