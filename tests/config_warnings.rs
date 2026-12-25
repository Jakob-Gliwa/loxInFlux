use std::process::Command;

#[test]
fn check_config_warns_on_ignored_keys_without_logging_values() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[telegraf]\nprotocol='execd'\nround_floats=true\nround_decimals='private-sentinel'\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_loxinflux"))
        .env_remove("RUST_LOG")
        .args([
            "--config-file",
            path.to_str().unwrap(),
            "--check-config",
            "--log-level",
            "warn",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("W!"));
    assert!(stderr.contains("telegraf.round_floats"));
    assert!(stderr.contains("telegraf.round_decimals"));
    assert!(stderr.contains("has no effect"));
    assert!(stderr.contains("future version"));
    assert!(!stderr.contains("private-sentinel"));
}

fn check_config(path: &std::path::Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_loxinflux"))
        .env_remove("RUST_LOG")
        .args([
            "--config-file",
            path.to_str().unwrap(),
            "--check-config",
            "--log-level",
            "warn",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn change_only_writes_are_announced_for_removal_with_the_telegraf_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for protocol in ["udp", "execd"] {
        std::fs::write(
            &path,
            format!("[telegraf]\nprotocol='{protocol}'\n[processing]\nonly_on_change=true\nheartbeat_interval=600\n"),
        )
        .unwrap();
        let stderr = check_config(&path);
        for expected in [
            "deprecated",
            "[[processors.dedup]]",
            "dedup_interval = \"600s\"",
            "[processors.dedup.tagpass]",
            "application = [\"loxInFlux\"]",
        ] {
            assert!(stderr.contains(expected), "{expected}: {stderr}");
        }
        if protocol == "execd" {
            let notice = stderr
                .lines()
                .filter(|l| !l.starts_with("Configuration valid"));
            assert!(notice.into_iter().all(|l| l.starts_with("W! ")), "{stderr}");
        }
    }
}

#[test]
fn the_shipped_template_does_not_use_anything_deprecated() {
    let template = concat!(env!("CARGO_MANIFEST_DIR"), "/config/default_config.toml");
    let stderr = check_config(template.as_ref());
    assert!(
        !stderr.contains("deprecated") && !stderr.contains("Deprecated"),
        "{stderr}"
    );
}
