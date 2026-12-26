use std::process::Command;

#[test]
fn the_installed_cli_can_list_its_commands() {
    let output = Command::new(env!("CARGO_BIN_EXE_replaylab"))
        .arg("--help")
        .output()
        .expect("start the ReplayLab binary");
    assert!(
        output.status.success(),
        "help failed with {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("client-review"));
}
