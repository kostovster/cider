// A macro, not a function: `insta::glob!` and the snapshot assertion read `file!()`, the
// module path and the test fn's name where the macro is called, so each corpus keeps its
// snapshot names and their `source:` headers.
macro_rules! corpus_snapshots {
    ($name:ident, $glob:literal, |$input:ident| $parse:expr) => {
        #[test]
        fn $name() {
            insta::glob!($glob, |path| {
                let $input = std::fs::read_to_string(path)
                    .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                let $input = $input.trim_end_matches('\n');
                let parsed = $parse;
                insta::with_settings!({
                    description => $input.to_owned(),
                    omit_expression => true,
                }, {
                    insta::assert_debug_snapshot!(parsed);
                });
            });
        }
    };
}
