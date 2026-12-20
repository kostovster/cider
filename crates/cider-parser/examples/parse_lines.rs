//! Measurement harness: parse each stdin line
//! and emit the one-line `Debug` of the resulting `ParsedRelease`, so an
//! offline script can classify failures. Line N of output corresponds to
//! line N of input.

use std::io::BufRead as _;

fn main() {
    let stdin = std::io::stdin();
    for line in stdin.lock().lines().map_while(Result::ok) {
        println!("{:?}", cider_parser::parse(&line));
    }
}
