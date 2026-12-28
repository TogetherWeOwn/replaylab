use std::io::Write;
use std::process::{Command, Stdio};

fn check(input: &str, plan: bool, code: i32) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_timing-proof"));
    if plan {
        cmd.arg("--plan");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(code), "{result:?}");
    String::from_utf8(result.stdout).unwrap()
}

const HEADER: &str = "10 100 1 1 3\n";
const START: &str = "F
G 6
S 23 11 11 1 0 0
U 1
S 24 11 12 1 1 1
U 1
S 25 11 12 0 0 0
U 1
S 26 11 13 1 1 1
U 1
G 7
S 25 12 12 1 0 0
S 26 12 13 1 1 1
S 26 13 13 1 0 0
P 13
A 3
D 3 26
";

#[test]
fn matching_display_cannot_hide_a_changed_step() {
    let full = format!("{HEADER}{START}");
    assert_eq!(check(&full, false, 0), "MATCH 17 7 0 1\n");
    let step = "S 24 11 12 1 1 1\n";
    let duplicated = check(&full.replace(step, &step.repeat(2)), false, 1);
    assert!(
        duplicated.starts_with("DIFFERENT 5 Some(Services(1)) Some(Step"),
        "{duplicated}"
    );
    for replacement in [
        "".into(),
        step.replace("24", "25"),
        step.replace("11 12", "12 11"),
    ] {
        let output = check(&full.replace(step, &replacement), false, 1);
        assert!(output.starts_with("DIFFERENT 4 Some(Step"), "{output}");
    }
    assert!(check(&full.replace("D 3 26\n", ""), false, 2).starts_with("INCOMPLETE 16 "));
    assert!(check(&format!("{full}F\n"), false, 1).starts_with("DIFFERENT 17 None"));
}

#[test]
fn predictions_do_not_count_as_measurements() {
    let output = check(HEADER, true, 0);
    let lines = START
        .lines()
        .map(|line| format!("? {line}\n"))
        .collect::<String>();
    assert_eq!(output, format!("PREDICTION 1 17\n{lines}END 17\n"));
    check(&format!("{HEADER}{output}"), false, 2);
    check(&format!("{HEADER}{START}"), true, 2);
    check(&format!("{HEADER}{START}bad\n"), false, 2);
}

#[test]
fn a_complete_opening_cannot_cover_a_missing_jump() {
    let input = format!("10 100 1 1 3 2 15 0 25 1\n{START}");
    assert!(check(&input, false, 2).starts_with("INCOMPLETE 17 "));
}
