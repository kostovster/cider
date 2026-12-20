//! Text and attribute values of a `tl`-parsed page, read with their character
//! references resolved.

use tl::{HTMLTag, Parser};

use crate::trackers;

/// The text inside `tag`, its character references resolved as
/// `trackers::resolve_references` resolves them.
pub fn text<'dom>(tag: &HTMLTag<'dom>, parser: &Parser<'dom>) -> String {
    trackers::resolve_references(&tag.inner_text(parser)).into_owned()
}

/// The value of `tag`'s `name` attribute, resolved as `text` resolves; `None`
/// when the attribute is absent or has no value.
pub fn attribute(tag: &HTMLTag<'_>, name: &str) -> Option<String> {
    tag.attributes()
        .get(name)
        .flatten()
        .map(|value| trackers::resolve_references(&value.as_utf8_str()).into_owned())
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use tl::Node;

    use super::attribute;

    #[test]
    fn attribute_resolves_its_value() {
        let page = r#"<a href="tracker.php?nm=dune&amp;f=2198" download>Dune</a>"#;
        assert_eq!(
            Some("tracker.php?nm=dune&f=2198".to_owned()),
            anchor_attribute(page, "href"),
            "the href reads with its reference resolved"
        );
        assert_eq!(
            None,
            anchor_attribute(page, "download"),
            "a valueless attribute reads as none"
        );
        assert_eq!(
            None,
            anchor_attribute(page, "title"),
            "an absent attribute reads as none"
        );
    }

    fn anchor_attribute(page: &str, name: &str) -> Option<String> {
        let dom = tl::parse(page, tl::ParserOptions::default()).expect("valid html");
        let anchor = dom
            .query_selector("a")
            .and_then(|mut anchors| anchors.next())
            .and_then(|handle| handle.get(dom.parser()))
            .and_then(Node::as_tag)
            .expect("the page holds an anchor");
        attribute(anchor, name)
    }
}
