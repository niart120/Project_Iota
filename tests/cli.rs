use std::process::Command;

#[test]
fn version_reports_package_version_on_stderr() {
    let output = Command::new(env!("CARGO_BIN_EXE_iota"))
        .arg("--version")
        .output()
        .expect("run iota");
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap().trim(),
        format!("iota {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn version_rejects_extra_arguments() {
    let output = Command::new(env!("CARGO_BIN_EXE_iota"))
        .args(["--version", "--unknown"])
        .output()
        .expect("run iota");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}

#[test]
fn invalid_configuration_precedes_port_binding() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let path = std::env::temp_dir().join(format!("iota-bad-{}-{port}.toml", std::process::id()));
    for (setting, key) in [
        ("unknown=1", "unknown"),
        ("mock_width=0", "mock_width"),
        ("max_captures=-1", "max_captures"),
        ("timeout_us='1'", "timeout_us"),
        ("input='invalid'", "input"),
        ("[log]\nlevel='typo'", "log.level"),
        ("[log]\nfiles=0", "files"),
        ("", "port"),
    ] {
        std::fs::write(&path, format!("port={port}\n{setting}")).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_iota"))
            .arg("--config")
            .arg(&path)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let msg = String::from_utf8_lossy(&output.stderr);
        assert!(msg.contains(key), "{msg}");
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn missing_config_is_fatal() {
    let output = Command::new(env!("CARGO_BIN_EXE_iota"))
        .args(["--config", "target/no-such-file/missing.toml"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing.toml"));
}
