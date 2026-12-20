//! Character references in a markup value, resolved where they resolve.

use std::borrow::Cow;

use quick_xml::escape;

/// `value` with each numeric character reference and each HTML5 named
/// reference in quick-xml's `escape-html` table (XML's `&amp;`, `&lt;`,
/// `&gt;`, `&quot;` and `&apos;` among them) resolved, once; any other `&`,
/// such as a bare one, a name outside that table, an invalid number or a
/// reference without its `;`, is kept as written.
#[must_use]
pub fn resolve_references(value: &str) -> Cow<'_, str> {
    value
        .split_once('&')
        .map_or(Cow::Borrowed(value), |(head, rest)| {
            Cow::Owned(rest.split('&').fold(head.to_owned(), |resolved, piece| {
                resolved + &resolve_reference(piece)
            }))
        })
}

// `piece` follows one `&`. What quick-xml cannot resolve there stays as written:
// a source that does not escape its `&` keeps its value whole, never dropped or
// replaced by another field.
fn resolve_reference(piece: &str) -> String {
    piece
        .split_once(';')
        .and_then(|(name, rest)| {
            escape::unescape_with(&format!("&{name};"), escape::resolve_html5_entity)
                .ok()
                .map(|resolved| resolved.into_owned() + rest)
        })
        .unwrap_or_else(|| format!("&{piece}"))
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::resolve_references;

    #[test]
    fn resolves_numeric_references_and_the_predefined_entities() {
        assert_eq!(
            "R&B <3 \"Live\" Don't Amélie '",
            resolve_references("R&amp;B &lt;3 &quot;Live&quot; Don&#039;t Am&#xE9;lie &apos;"),
            "every predefined entity and numeric reference is resolved"
        );
    }

    #[test]
    fn resolves_the_html5_named_references_in_quick_xmls_table() {
        assert_eq!(
            "Ikonika \u{2013} Aerotropolis\u{a0}\u{2026} \u{2019}97",
            resolve_references("Ikonika &ndash; Aerotropolis&nbsp;&hellip; &rsquo;97"),
            "an HTML5 named reference in quick-xml's table is resolved"
        );
    }

    #[test]
    fn keeps_an_ampersand_it_cannot_resolve() {
        let kept = "Tom & Jerry; AT&T &#0;&#x110000;&bogus;&fjlig; &amp";
        assert_eq!(
            kept,
            resolve_references(kept),
            "an ampersand that starts no resolvable reference is kept as written"
        );
    }

    #[test]
    fn resolves_each_reference_once() {
        assert_eq!(
            "&amp; &#38;",
            resolve_references("&amp;amp; &amp;#38;"),
            "a resolved reference is not resolved again"
        );
    }
}
