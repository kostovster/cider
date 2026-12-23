use cider_common::config::SECRET_DISPLAY;

const HTML_MARKERS: &[&str] = &["<!doctype html", "<html"];
const RAW_TEXT_ELEMENTS: &[&str] = &["script", "style"];
// Stands in for the text of an HTML page that shows none: a script-only page, or one whose head runs past the body cap.
const TEXTLESS_PAGE: &str = "<web page with no visible text>";

// Any other body as received (XML and JSON errors carry their diagnosis in the markup).
pub fn body_excerpt(body: &str) -> String {
    let is_html = HTML_MARKERS.iter().any(|marker| {
        body.as_bytes()
            .windows(marker.len())
            .any(|window| window.eq_ignore_ascii_case(marker.as_bytes()))
    });
    if is_html {
        let text = html_text(body);
        cider_common::redact::log_excerpt(if text.is_empty() {
            TEXTLESS_PAGE
        } else {
            &text
        })
    } else {
        cider_common::redact::log_excerpt(body)
    }
}

// Each dropped tag leaves a space, so stripping never joins two fragments of an echoed credential that `map_response`'s strike saw apart.
fn html_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut text = String::new();
    let mut at = 0;
    while let Some(open) = lower[at..].find('<').map(|offset| at + offset) {
        text.push_str(&html[at..open]);
        let tag = &lower[open..];
        let resume = if tag.starts_with(SECRET_DISPLAY) {
            text.push_str(SECRET_DISPLAY);
            Some(SECRET_DISPLAY.len())
        } else {
            text.push(' ');
            if tag.starts_with("<!--") {
                tag.find("-->").map(|end| end + "-->".len())
            } else if let Some(element) = RAW_TEXT_ELEMENTS
                .iter()
                .find(|element| opens_element(tag, element))
            {
                tag.find(&format!("</{element}"))
                    .and_then(|close| tag_len(&tag[close..]).map(|len| close + len))
            } else {
                tag_len(tag)
            }
        };
        let Some(len) = resume else {
            at = html.len();
            break;
        };
        at = open + len;
    }
    text.push_str(&html[at..]);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// Whether `tag` opens `element` itself, not a custom element whose name merely starts with it (`<style-guide>`).
fn opens_element(tag: &str, element: &str) -> bool {
    tag[1..].strip_prefix(element).is_some_and(|rest| {
        rest.starts_with(|c: char| c == '>' || c == '/' || c.is_ascii_whitespace())
    })
}

// A `SECRET_DISPLAY` mark the strike left in an attribute does not close the tag.
fn tag_len(tag: &str) -> Option<usize> {
    let mut from = 1;
    loop {
        let end = from + tag[from..].find('>')? + 1;
        if !tag[..end].ends_with(SECRET_DISPLAY) {
            return Some(end);
        }
        from = end;
    }
}

#[cfg(test)]
mod test {
    use reqwest::StatusCode;

    use crate::error::HttpError;

    #[test]
    fn an_html_error_page_renders_as_its_plain_text() {
        let err = HttpError::Upstream {
            status: StatusCode::UNAUTHORIZED,
            body: "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n  <title>Sign in</title>\n  \
                   <style>body { font-family: sans-serif; }</style>\n  \
                   <script>window.login = 1 < 2;</script>\n  <!-- build <b>1234</b> -->\n\
                   </head>\n<body>\n  <h1>Authentication\t  required</h1>\n  \
                   <p>Session <redacted> expired.</p>\n</body>\n</html>\n"
                .to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!(
            "upstream 401 Unauthorized: Sign in Authentication required Session <redacted> expired.",
            err.to_string()
        );
    }

    #[test]
    fn stripping_html_never_joins_text_split_by_a_tag() {
        let err = HttpError::Upstream {
            status: StatusCode::FORBIDDEN,
            body: "<html><p>apikey=se<i></i>cret<!-- x -->value</p></html>".to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!(
            "upstream 403 Forbidden: apikey=se cret value",
            err.to_string()
        );
    }

    #[test]
    fn a_custom_element_named_like_script_or_style_keeps_its_text() {
        let err = HttpError::Upstream {
            status: StatusCode::BAD_GATEWAY,
            body: "<html><body><style-guide>Upstream unreachable</style-guide>\
                   <script-note>retry later</script-note></body></html>"
                .to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!(
            "upstream 502 Bad Gateway: Upstream unreachable retry later",
            err.to_string()
        );
    }

    #[test]
    fn a_redaction_mark_inside_a_tag_drops_the_whole_tag() {
        let err = HttpError::Upstream {
            status: StatusCode::UNAUTHORIZED,
            body: "<html><a href=\"/login?apikey=<redacted>&next=%2Fqueue\">Sign in</a></html>"
                .to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!("upstream 401 Unauthorized: Sign in", err.to_string());
    }

    #[test]
    fn an_html_body_cut_inside_a_tag_ends_its_text() {
        let err = HttpError::Upstream {
            status: StatusCode::UNAUTHORIZED,
            body: "<html><p>Sign in</p><a href=\"/login?next=%2Fqueue".to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!("upstream 401 Unauthorized: Sign in", err.to_string());
    }

    #[test]
    fn an_html_body_cut_inside_a_comment_ends_its_text() {
        let err = HttpError::Upstream {
            status: StatusCode::UNAUTHORIZED,
            body: "<html><p>Sign in</p><!-- build 1234 <b>debug</b>".to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!("upstream 401 Unauthorized: Sign in", err.to_string());
    }

    #[test]
    fn an_html_body_cut_inside_a_script_ends_its_text() {
        let err = HttpError::Upstream {
            status: StatusCode::UNAUTHORIZED,
            body: "<html><p>Sign in</p><script>var next = \"/queue\";".to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!("upstream 401 Unauthorized: Sign in", err.to_string());
    }

    #[test]
    fn an_html_page_with_no_visible_text_says_so() {
        let err = HttpError::Upstream {
            status: StatusCode::FORBIDDEN,
            body: "<!DOCTYPE html><html><head><script>location.href = \"/login\";</script>\
                   </head><body></body></html>"
                .to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!(
            "upstream 403 Forbidden: <web page with no visible text>",
            err.to_string()
        );
    }

    #[test]
    fn an_html_error_page_excerpt_is_bounded() {
        let err = HttpError::Upstream {
            status: StatusCode::BAD_GATEWAY,
            body: format!("<html><body><p>{}</p></body></html>", "word ".repeat(1000)),
            retry_after: None,
            challenged: false,
        };

        assert_eq!(
            format!("upstream 502 Bad Gateway: {}wo…", "word ".repeat(102)),
            err.to_string()
        );
    }

    #[test]
    fn an_xml_error_body_keeps_its_markup() {
        let err = HttpError::Upstream {
            status: StatusCode::BAD_REQUEST,
            body: r#"<error code="100" description="Incorrect user credentials"/>"#.to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!(
            r#"upstream 400 Bad Request: <error code="100" description="Incorrect user credentials"/>"#,
            err.to_string()
        );
    }
}
