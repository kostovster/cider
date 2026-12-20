#![cfg(feature = "web-embedded")]

#[derive(rust_embed::Embed)]
#[folder = "$CARGO_MANIFEST_DIR/../../web/dist"]
pub struct Assets;
