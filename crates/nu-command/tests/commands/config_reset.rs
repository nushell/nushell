use nu_test_support::prelude::*;
use nu_test_support::tester::NuTester;

#[test]
fn config_reset_with_both_flags_writes_both_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut tester = NuTester::new();
    tester.engine_state.config_dirs.config_home = dir.path().to_path_buf();

    let _: Value = tester.run("config reset --nu --env --without-backup")?;

    assert!(dir.path().join("config.nu").exists());
    assert!(dir.path().join("env.nu").exists());
    Ok(())
}

#[test]
fn config_reset_reports_a_failed_write() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut tester = NuTester::new();
    tester.engine_state.config_dirs.config_home = dir.path().join("missing_dir");

    let result: Result<Value> = tester.run("config reset --nu --without-backup");
    assert!(result.is_err());
    Ok(())
}
