use super::*;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[test]
fn frozen_go_ids() {
    let model = SearchModel::load(MODEL, &default_model_dir().unwrap()).unwrap();
    let cases: Vec<(String, Vec<u32>)> =
        serde_json::from_str(include_str!("../fixtures/go-token-ids.json")).unwrap();
    for (input, expected) in cases {
        let actual = model.wordpiece_framed_ids(&input, 2, 3, 256).unwrap();
        assert_eq!(actual, expected, "{input:?}");
    }
}

#[test]
#[ignore = "requires the pinned model and SEM_TOKEN_ORACLE executable"]
fn generated_go_ids() {
    let dir = default_model_dir().unwrap();
    let model = SearchModel::load(MODEL, &dir).unwrap();
    // The oracle accepts the tokenizer path, then reads one JSON string and
    // writes one JSON array of token IDs per line.
    let executable = std::env::var_os("SEM_TOKEN_ORACLE").expect("set SEM_TOKEN_ORACLE");
    let mut oracle = Command::new(executable)
        .arg(dir.join("tokenizer.json"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut send = oracle.stdin.take().unwrap();
    let mut receive = BufReader::new(oracle.stdout.take().unwrap());
    let atoms = prop::sample::select(vec![
        "red",
        "a",
        "quickly",
        " ",
        "\t",
        "İ",
        "ğ",
        "ς",
        "東",
        "猫",
        ".",
        "\u{00a0}",
        "\u{2009}",
        "\u{202f}",
        "\u{fffd}",
        "👩‍💻",
        "[PAD]",
        "[UNK]",
        "[CLS]",
        "[SEP]",
        "[MASK]",
        "[CL\0S]",
        "[",
    ]);
    let pieces = prop_oneof![
        3 => prop::collection::vec(atoms, 1..100),
        1 => prop::collection::vec(prop::sample::select(vec![
            "[PAD]", "[CLS]", "[SEP]", "[MASK]", "[UNK]"
        ]), 12..160),
    ];
    let inputs = (pieces, 0..4u8).prop_map(|(parts, boundary)| {
        let mut text = match boundary {
            1 => "red ".repeat(253),
            2 => "understanding ".repeat(255),
            _ => String::new(),
        };
        text.push_str(&parts.concat());
        text
    });
    // Keep one Go tokenizer alive for every case, including shrinking retries.
    let oracle_io = std::cell::RefCell::new((&mut send, &mut receive));
    let mut runner = TestRunner::new(Config {
        cases: 512,
        source_file: Some(file!()),
        ..Config::default()
    });
    let result = runner.run(&inputs, |text| {
        let mut io = oracle_io.borrow_mut();
        writeln!(io.0, "{}", serde_json::to_string(&text).unwrap()).unwrap();
        io.0.flush().unwrap();
        let mut line = String::new();
        assert!(io.1.read_line(&mut line).unwrap() > 0, "Go oracle exited");
        let expected: Vec<u32> = serde_json::from_str(&line).unwrap();
        let actual = model.wordpiece_framed_ids(&text, 2, 3, 256).unwrap();
        prop_assert_eq!(actual, expected);
        Ok(())
    });
    drop(send);
    assert!(oracle.wait().unwrap().success());
    result.unwrap();
}
