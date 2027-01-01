use nu_test_support::prelude::*;

#[test]
fn from_ssv_text_to_table(playground: Playground) -> Result {
    playground.file("oc_get_svc.txt", indoc::indoc!{"
        NAME              LABELS                                    SELECTOR                  IP              PORT(S)
        docker-registry   docker-registry=default                   docker-registry=default   172.30.78.158   5000/TCP
        kubernetes        component=apiserver,provider=kubernetes   <none>                    172.30.0.2      443/TCP
        kubernetes-ro     component=apiserver,provider=kubernetes   <none>                    172.30.0.1      80/TCP
    "})?;

    let code = "
        open oc_get_svc.txt
        | from ssv
        | get 0
        | get IP
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("172.30.78.158")
}

#[test]
fn from_ssv_text_to_table_with_separator_specified(playground: Playground) -> Result {
    playground.file("oc_get_svc.txt", indoc::indoc!{"
        NAME              LABELS                                    SELECTOR                  IP              PORT(S)
        docker-registry   docker-registry=default                   docker-registry=default   172.30.78.158   5000/TCP
        kubernetes        component=apiserver,provider=kubernetes   <none>                    172.30.0.2      443/TCP
        kubernetes-ro     component=apiserver,provider=kubernetes   <none>                    172.30.0.1      80/TCP
    "})?;

    let code = "
        open oc_get_svc.txt
        | from ssv --minimum-spaces 3
        | get 0
        | get IP
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("172.30.78.158")
}

#[test]
fn from_ssv_text_treating_first_line_as_data_with_flag(playground: Playground) -> Result {
    playground.file("oc_get_svc.txt", indoc::indoc!{"
        docker-registry   docker-registry=default                   docker-registry=default   172.30.78.158   5000/TCP
        kubernetes        component=apiserver,provider=kubernetes   <none>                    172.30.0.2      443/TCP
        kubernetes-ro     component=apiserver,provider=kubernetes   <none>                    172.30.0.1      80/TCP
    "})?;

    let aligned_code = "
        open oc_get_svc.txt
        | from ssv --noheaders -a
        | first
        | get column0
    ";

    let separator_code = "
        open oc_get_svc.txt
        | from ssv --noheaders
        | first
        | get column0
    ";

    test()
        .cwd(playground.path())
        .run(aligned_code)
        .expect_value_eq("docker-registry")?;
    test()
        .cwd(playground.path())
        .run(separator_code)
        .expect_value_eq("docker-registry")
}

#[test]
fn from_ssv_numbers_fields_per_row() -> Result {
    test()
        .run(r#""one\ntwo  three\nfour" | from ssv --noheaders"#)
        .expect_value_eq([
            test_record! {"column0" => "one"},
            test_record! {"column0" => "two", "column1" => "three"},
            test_record! {"column0" => "four"},
        ])
}

#[test]
fn from_ssv_checks_utf8_as_rows_are_read() -> Result {
    let mut nu = test().cwd("tests/fixtures/formats");
    nu.run("open invalid_utf8.txt | from ssv --noheaders | first | get column0")
        .expect_value_eq("valid line")?;
    let err = nu
        .run("open invalid_utf8.txt | from ssv --noheaders")
        .expect_shell_error()?;
    assert!(matches!(err, ShellError::NonUtf8 { .. }));
    nu.run("do -i { open invalid_utf8.txt | from ssv --noheaders } | last | get column0")
        .expect_value_eq("last line")
}

#[test]
fn const_from_ssv() -> Result {
    test()
        .run("const rows = \"FOO   BAR\\n1   2\" | from ssv; $rows.0.BAR")
        .expect_value_eq("2")?;

    test()
        .run("const rows = \"A  B\\n1  2\" | from ssv --noheaders --aligned-columns; $rows.1.column1")
        .expect_value_eq("2")
}

#[test]
fn const_from_ssv_errors_fail_at_parse_time() -> Result {
    let err = test()
        .run("const x = 'A  B\n1  2' | from ssv --minimum-spaces (-1); 'unused'")
        .expect_parse_error()?;
    assert!(matches!(err, ParseError::ParseTimeEval { .. }));
    Ok(())
}
