use super::pipeline::foreground::with_nu;
use nu_test_support::prelude::*;
use std::{io, process::Stdio};

#[test]
#[deps(NU)]
fn ps_long_reports_controlling_tty() -> Result {
    let code = "(ps -l | where pid == $nu.pid | first | get tty) == (^tty | str replace /dev/ '')";
    let output = with_nu(&["-n", "-c", code], |_, output| io::read_to_string(output))?;
    assert_eq!(output, "true\n");
    Ok(())
}

#[test]
#[deps(NU)]
fn ps_long_reports_null_tty_without_controlling_terminal() -> Result {
    let code = "ps -l | where pid == $nu.pid | first | get tty | describe";
    let mut nu = std::process::Command::new(NU.path());
    nu.args(["-n", "-c", code]).stdin(Stdio::null());
    nu_system::prepare_background_command(&mut nu);
    let output = nu.output()?;
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "nothing");
    Ok(())
}
