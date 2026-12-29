//! No input panics the parser, and whatever parses prints back to the same statement.
#![no_main]

use libfuzzer_sys::fuzz_target;
use switchboard_dialect::parse;

fuzz_target!(|text: &str| {
    for statement in parse(text).unwrap_or_default() {
        let printed = statement.to_string();
        assert_eq!(parse(&printed), Ok(vec![statement]), "{printed}");
    }
});
