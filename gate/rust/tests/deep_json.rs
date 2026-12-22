use omb_gate::json::{MAX_DEPTH, STACK_BYTES, parse, stringify};

fn nested(depth: usize) -> String {
    format!("{}1{}", "[".repeat(depth), "]".repeat(depth))
}

#[test]
fn reads_and_writes_a_value_at_the_depth_limit_and_no_deeper() {
    std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(|| {
            let deepest = nested(MAX_DEPTH);
            assert_eq!(stringify(&parse(&deepest).unwrap()), deepest);
            assert!(parse(&nested(MAX_DEPTH + 1)).is_none());
            assert!(parse(&nested(3_000_000)).is_none());
            let quoted = format!(
                r#"["{}\"{}"]"#,
                "[".repeat(MAX_DEPTH),
                "{".repeat(MAX_DEPTH)
            );
            assert!(parse(&quoted).is_some());
            assert!(parse("[1] 2").is_none());
        })
        .unwrap()
        .join()
        .unwrap();
}
