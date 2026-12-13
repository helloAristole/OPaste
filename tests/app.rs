use std::process::Command;

#[test]
fn isolated_smoke_test_exits_after_flushing_synthetic_history() {
    let status = Command::new(env!("CARGO_BIN_EXE_opaste"))
        .arg("--smoke-test")
        .status()
        .unwrap();
    assert!(status.success());
}
