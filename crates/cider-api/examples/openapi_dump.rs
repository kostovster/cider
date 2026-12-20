//! Print the pretty-printed OpenAPI JSON document to stdout.
//!
//! Used by `cargo xtask openapi:gen` / `openapi:check` so the codegen
//! pipeline does not need a live `ciderd` running. Invoke via:
//!
//! ```sh
//! cargo run --example openapi_dump -p cider-api
//! ```

fn main() {
    let value = &*cider_api::openapi::OPENAPI_JSON;
    match serde_json::to_string_pretty(value) {
        Ok(s) => println!("{s}"),
        Err(e) => {
            eprintln!("serialise OPENAPI_JSON: {e}");
            std::process::exit(1);
        }
    }
}
