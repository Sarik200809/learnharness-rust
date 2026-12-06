//! Differential test: `to_ts_json` against a real Node's
//! `JSON.stringify(JSON.parse(x), null, "\t")`. Skipped without `node`.

use std::io::Write;
use std::process::{Command, Stdio};

use lh_store::{parse_ts_json, to_ts_json};
use rand::{rngs::StdRng, Rng, SeedableRng};

fn node_stringify(input: &str) -> Option<String> {
    let script = r#"process.stdout.write(JSON.stringify(JSON.parse(require("fs").readFileSync(0, "utf8")), null, "\t"))"#;
    let mut child = Command::new("node")
        .args(["-e", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(input.as_bytes()).ok()?;
    let out = child.wait_with_output().ok()?;
    assert!(out.status.success(), "node failed");
    Some(String::from_utf8(out.stdout).unwrap())
}

fn random_input() -> String {
    let mut rng = StdRng::seed_from_u64(0x1ea7);
    let mut items: Vec<String> = Vec::new();
    // Any finite double.
    for _ in 0..40_000 {
        let f = f64::from_bits(rng.random::<u64>());
        if f.is_finite() {
            items.push(format!("{f:e}"));
        }
    }
    // Everyday magnitudes, long literals and large integers.
    for _ in 0..20_000 {
        let exp = rng.random_range(-30..30);
        items.push(format!(
            "{}.{}e{exp}",
            rng.random_range(0..1000u32),
            rng.random::<u64>()
        ));
        items.push(rng.random::<i64>().to_string());
        items.push(format!(
            "{}",
            rng.random_range(-1_000_000.0..1_000_000.0f64)
        ));
    }
    for exp in -330..=308 {
        items.push(format!("1e{exp}"));
        items.push(format!("-9.5e{}", exp.min(307)));
    }
    // Strings over every escape class, including lone surrogates.
    for unit in (0u32..0x100).chain([
        0x2028, 0x2029, 0xd7ff, 0xd800, 0xdbff, 0xdc00, 0xdfff, 0xe000, 0xfdd0, 0xffff,
    ]) {
        items.push(format!("\"a\\u{unit:04x}b\""));
    }
    items.push(r#""\ud83d\ude00 \/ \\ud800 é 😀""#.into());
    items.push(r#"{"b":1,"10":2,"01":3,"2":4,"4294967294":5,"4294967295":6,"-1":7,"__proto__":8,"b":9,"0":[],"":{}}"#.into());
    format!("{{\"items\":[{}]}}", items.join(","))
}

#[test]
fn matches_node_json_stringify() {
    let input = random_input();
    let Some(expected) = node_stringify(&input) else {
        eprintln!("node not found; differential test skipped");
        return;
    };
    let actual = to_ts_json(&parse_ts_json(&input).unwrap());
    for (n, (a, e)) in actual.lines().zip(expected.lines()).enumerate() {
        assert_eq!(a, e, "line {n}");
    }
    assert_eq!(actual.len(), expected.len());
}
