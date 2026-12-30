use super::value::SemverValue;
use nu_engine::command_prelude::*;
use nu_protocol::{Parameter, shell_error::generic::GenericError};

#[derive(Clone)]
pub struct SemverBump;

impl Command for SemverBump {
    fn name(&self) -> &str {
        "semver bump"
    }

    fn signature(&self) -> Signature {
        Signature::build("semver bump")
            .input_output_types(vec![
                (Type::Custom("semver".into()), Type::Custom("semver".into())),
                (Type::String, Type::Custom("semver".into())),
            ])
            .switch(
                "ignore-errors",
                "If the input is not a valid semver version, return the original input unchanged",
                Some('i'),
            )
            .switch(
                "preserve-build-metadata",
                "Preserve the existing build metadata from the input version",
                Some('p'),
            )
            .switch(
                "loose",
                "Allow common non-strict prefixes such as v1.2.3, v.1.2.3, v:1.2.3, v-1.2.3, or v_1.2.3 when parsing string input; the prefix is preserved on the result",
                Some('l'),
            )
            .named(
                "build-metadata",
                SyntaxShape::String,
                "Additionally set the build metadata. Takes precedence over --preserve-build-metadata",
                Some('b'),
            )
            .param(Parameter::Required(
                PositionalArg::new("level", SyntaxShape::String)
                    .desc("The level to bump: major, minor, patch, alpha, beta, rc, release.")
                    .completion(Completion::new_list(&[
                        "major", "minor", "patch", "alpha", "beta", "rc", "release",
                    ])),
            ))
            .category(Category::Filters)
    }

    fn description(&self) -> &str {
        "Bump a semantic version to the next level."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["version", "increment", "major", "minor", "patch"]
    }

    fn examples(&self) -> Vec<Example<'static>> {
        vec![
            Example {
                description: "Bump major version",
                example: "'1.2.3' | into semver | semver bump major",
                result: Some(SemverValue::test_value("2.0.0")),
            },
            Example {
                description: "Bump minor version",
                example: "'1.2.3' | into semver | semver bump minor",
                result: Some(SemverValue::test_value("1.3.0")),
            },
            Example {
                description: "Bump patch version",
                example: "'1.2.3' | into semver | semver bump patch",
                result: Some(SemverValue::test_value("1.2.4")),
            },
            Example {
                description: "Bump patch version with string input",
                example: "'1.2.3' | semver bump patch",
                result: Some(SemverValue::test_value("1.2.4")),
            },
            Example {
                description: "Add alpha prerelease",
                example: "'1.2.3' | into semver | semver bump alpha",
                result: Some(SemverValue::test_value("1.2.3-alpha.1")),
            },
            Example {
                description: "Remove prerelease",
                example: "'1.2.3-alpha' | into semver | semver bump release",
                result: Some(SemverValue::test_value("1.2.3")),
            },
            Example {
                description: "Bump with preserved build metadata",
                example: "'1.2.3+build.5' | into semver | semver bump patch --preserve-build-metadata",
                result: Some(SemverValue::test_value("1.2.4+build.5")),
            },
            Example {
                // Assert via `to text` so the example locks the display prefix;
                // SemverValue equality ignores prefix by design.
                description: "Bump a loosely-prefixed version string",
                example: "'v1.2.3' | semver bump patch --loose | to text",
                result: Some(Value::test_string("v1.2.4")),
            },
            Example {
                // Assert via `to text` so the example locks the display prefix;
                // SemverValue equality ignores prefix by design.
                description: "Bump after converting with --loose (prefix is preserved)",
                example: "'v1.2.3' | into semver --loose | semver bump major | to text",
                result: Some(Value::test_string("v2.0.0")),
            },
            Example {
                description: "Set new build metadata while bumping",
                example: "'1.2.3' | semver bump patch --build-metadata build.9 | to text",
                result: Some(Value::test_string("1.2.4+build.9")),
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let level: Spanned<String> = call.req(engine_state, stack, 0)?;
        let ignore_errors = call.has_flag(engine_state, stack, "ignore-errors")?;
        let build_metadata: Option<Spanned<String>> =
            call.get_flag(engine_state, stack, "build-metadata")?;
        let preserve_build_metadata =
            call.has_flag(engine_state, stack, "preserve-build-metadata")?;
        let loose = call.has_flag(engine_state, stack, "loose")?;
        let head = call.head;

        input.map(
            move |value| {
                bump_value_with_options(
                    &value,
                    level.as_str(),
                    head,
                    ignore_errors,
                    build_metadata.as_ref().map(Spanned::as_str),
                    preserve_build_metadata,
                    loose,
                )
                .unwrap_or_else(|err| Value::error(err, head))
            },
            engine_state.signals(),
        )
    }
}

fn bump_value_with_options(
    input: &Value,
    level: Spanned<&str>,
    head: Span,
    ignore_errors: bool,
    build_metadata: Option<Spanned<&str>>,
    preserve_build_metadata: bool,
    loose: bool,
) -> Result<Value, ShellError> {
    let semver_val = match SemverValue::try_from_value(input, loose) {
        Ok(semver) => semver,
        Err(err) => {
            if ignore_errors {
                return Ok(input.clone());
            }
            return Err(err);
        }
    };

    let original_build = semver_val.version.build.clone();

    let result = match level.item {
        "major" => semver_val.bump_major(input.span())?,
        "minor" => semver_val.bump_minor(input.span())?,
        "patch" => semver_val.bump_patch(input.span())?,
        "alpha" | "beta" | "rc" => semver_val.bump_prerelease(level.item, input.span())?,
        "release" => semver_val.bump_release(),
        _ => {
            return Err(ShellError::Generic(
                GenericError::new(
                    "Invalid bump level",
                    format!("'{}' is not a valid bump level", level.item),
                    level.span,
                )
                .with_help("valid levels: major, minor, patch, alpha, beta, rc, release"),
            ));
        }
    };

    let result = match (build_metadata, preserve_build_metadata) {
        (Some(metadata), _) => result.set_build_metadata(metadata.item, metadata.span)?,
        (None, true) => SemverValue::with_prefix(
            semver::Version {
                build: original_build,
                ..result.version
            },
            result.prefix,
        ),
        (None, false) => result,
    };

    Ok(Value::custom(Box::new(result), head))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_semver_value(version: &str) -> Value {
        let semver = SemverValue::new(semver::Version::parse(version).unwrap());
        Value::custom(Box::new(semver), Span::test_data())
    }

    fn get_semver_from_value(value: &Value) -> String {
        match value {
            Value::Custom { val, .. } => {
                let semver = val.as_any().downcast_ref::<SemverValue>().unwrap();
                semver.display()
            }
            _ => panic!("Expected Custom value"),
        }
    }

    fn bump(
        input: &Value,
        level: &str,
        ignore_errors: bool,
        build_metadata: Option<&str>,
        preserve_build_metadata: bool,
        loose: bool,
    ) -> Result<Value, ShellError> {
        bump_value_with_options(
            input,
            level.into_spanned(Span::test_data()),
            Span::test_data(),
            ignore_errors,
            build_metadata.map(|m| m.into_spanned(Span::test_data())),
            preserve_build_metadata,
            loose,
        )
    }

    #[test]
    fn test_bump_major() {
        let input = create_semver_value("1.2.3");
        let result = bump(&input, "major", false, None, false, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "2.0.0");
    }

    #[test]
    fn test_bump_minor() {
        let input = create_semver_value("1.2.3");
        let result = bump(&input, "minor", false, None, false, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "1.3.0");
    }

    #[test]
    fn test_bump_patch() {
        let input = create_semver_value("1.2.3");
        let result = bump(&input, "patch", false, None, false, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "1.2.4");
    }

    #[test]
    fn test_bump_alpha() {
        let input = create_semver_value("1.2.3");
        let result = bump(&input, "alpha", false, None, false, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "1.2.3-alpha.1");
    }

    #[test]
    fn test_bump_beta() {
        let input = create_semver_value("1.2.3");
        let result = bump(&input, "beta", false, None, false, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "1.2.3-beta.1");
    }

    #[test]
    fn test_bump_rc() {
        let input = create_semver_value("1.2.3");
        let result = bump(&input, "rc", false, None, false, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "1.2.3-rc.1");
    }

    #[test]
    fn test_bump_release() {
        let input = create_semver_value("1.2.3-alpha.1");
        let result = bump(&input, "release", false, None, false, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "1.2.3");
    }

    #[test]
    fn test_bump_invalid_level() {
        let input = create_semver_value("1.2.3");
        let result = bump(&input, "invalid", false, None, false, false);
        assert!(result.is_err());
    }

    #[test]
    fn test_bump_string_input_is_supported() {
        let input = Value::string("1.2.3", Span::test_data());
        let result = bump(&input, "major", false, None, false, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "2.0.0");
    }

    #[test]
    fn test_bump_string_input_with_build_metadata() {
        let input = Value::string("1.2.3", Span::test_data());
        let result = bump(&input, "minor", false, Some("build"), false, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "1.3.0+build");
    }

    #[test]
    fn test_bump_ignore_errors_for_invalid_input() {
        let input = Value::string("not-a-version", Span::test_data());
        let result = bump(&input, "major", true, None, false, false).unwrap();
        assert!(matches!(result, Value::String { .. }));
    }

    #[test]
    fn test_bump_wrong_custom_value() {
        let input = Value::int(42, Span::test_data());
        let result = bump(&input, "major", false, None, false, false);
        assert!(result.is_err());
    }

    #[test]
    fn test_bump_with_prerelease() {
        let input = create_semver_value("1.2.3-alpha.1");
        let result = bump(&input, "major", false, None, false, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "2.0.0");
    }

    #[test]
    fn test_bump_with_build_metadata() {
        let input = create_semver_value("1.2.3+build.1");
        let result = bump(&input, "minor", false, None, false, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "1.3.0");
    }

    #[test]
    fn test_bump_preserve_build_metadata() {
        let input = create_semver_value("1.2.3+build.5");
        let result = bump(&input, "patch", false, None, true, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "1.2.4+build.5");
    }

    #[test]
    fn test_bump_preserve_build_metadata_major() {
        let input = create_semver_value("1.2.3+build.1");
        let result = bump(&input, "major", false, None, true, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "2.0.0+build.1");
    }

    #[test]
    fn test_bump_build_metadata_takes_precedence() {
        let input = create_semver_value("1.2.3+build.1");
        let result = bump(&input, "patch", false, Some("override"), true, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "1.2.4+override");
    }

    #[test]
    fn test_bump_prerelease_preserves_build_metadata() {
        let input = create_semver_value("1.2.3+build.1");
        let result = bump(&input, "alpha", false, None, true, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "1.2.3-alpha.1+build.1");
    }

    #[test]
    fn test_bump_prerelease_overflow_uses_input_span() {
        use nu_protocol::shell_error::ErrorSite;

        let input_span = Span::new(0, 32);
        let input = Value::string(format!("1.2.3-alpha.{}", u64::MAX), input_span);
        let err = bump_value_with_options(
            &input,
            "alpha".into_spanned(Span::new(47, 52)),
            Span::new(35, 46),
            false,
            None,
            false,
            false,
        )
        .expect_err("prerelease overflow should fail");

        assert!(matches!(
            err,
            ShellError::Generic(GenericError {
                site: ErrorSite::Span(actual),
                ..
            }) if actual == input_span
        ));
    }

    #[test]
    fn test_bump_loose_string_preserves_prefix() {
        let input = Value::string("v1.2.3", Span::test_data());
        let result = bump(&input, "major", false, None, false, true).unwrap();
        assert_eq!(get_semver_from_value(&result), "v2.0.0");

        let input = Value::string("v.1.2.3", Span::test_data());
        let result = bump(&input, "patch", false, None, false, true).unwrap();
        assert_eq!(get_semver_from_value(&result), "v.1.2.4");

        let input = Value::string("v:1.2.3", Span::test_data());
        let result = bump(&input, "minor", false, None, false, true).unwrap();
        assert_eq!(get_semver_from_value(&result), "v:1.3.0");

        let input = Value::string("v-1.2.3", Span::test_data());
        let result = bump(&input, "major", false, None, false, true).unwrap();
        assert_eq!(get_semver_from_value(&result), "v-2.0.0");

        let input = Value::string("v_1.2.3", Span::test_data());
        let result = bump(&input, "patch", false, None, false, true).unwrap();
        assert_eq!(get_semver_from_value(&result), "v_1.2.4");
    }

    #[test]
    fn test_bump_loose_required_for_prefixed_string() {
        let input = Value::string("v1.2.3", Span::test_data());
        let result = bump(&input, "major", false, None, false, false);
        assert!(result.is_err());
    }

    #[test]
    fn test_bump_preserves_prefix_from_semver_value() {
        let input = Value::custom(
            Box::new(SemverValue::parse("v1.2.3", true).unwrap()),
            Span::test_data(),
        );
        // Prefix is already on the value; --loose is not required to keep it.
        let result = bump(&input, "major", false, None, false, false).unwrap();
        assert_eq!(get_semver_from_value(&result), "v2.0.0");
    }

    #[test]
    fn test_bump_invalid_build_metadata_uses_metadata_span() {
        use nu_protocol::shell_error::ErrorSite;

        let input = create_semver_value("1.2.3");
        let head_span = Span::new(10, 21);
        let level_span = Span::new(22, 27);
        let metadata_span = Span::new(45, 59);

        let err = bump_value_with_options(
            &input,
            "patch".into_spanned(level_span),
            head_span,
            false,
            Some("bad metadata!".into_spanned(metadata_span)),
            false,
            false,
        )
        .expect_err("invalid build metadata should fail");

        assert!(matches!(
            err,
            ShellError::Generic(GenericError {
                site: ErrorSite::Span(actual),
                ..
            }) if actual == metadata_span
        ));
    }

    #[test]
    fn test_bump_invalid_level_uses_level_span() {
        use nu_protocol::shell_error::ErrorSite;

        let input = create_semver_value("1.2.3");
        let head_span = Span::new(10, 21);
        let level_span = Span::new(22, 29);

        let err = bump_value_with_options(
            &input,
            "invalid".into_spanned(level_span),
            head_span,
            false,
            None,
            false,
            false,
        )
        .expect_err("invalid bump level should fail");

        assert!(matches!(
            err,
            ShellError::Generic(GenericError {
                site: ErrorSite::Span(actual),
                ..
            }) if actual == level_span
        ));
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use nu_protocol::shell_error::ErrorSite;
    use nu_test_support::TestResultExt;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(SemverBump)
    }

    #[test]
    fn test_invalid_build_metadata_error_has_known_span() -> nu_test_support::Result {
        let mut tester = nu_test_support::test();
        let err = tester
            .run("'1.2.3' | semver bump patch --build-metadata 'bad metadata!'")
            .expect_shell_error()?;

        let ShellError::Generic(GenericError {
            error,
            site: ErrorSite::Span(span),
            ..
        }) = err
        else {
            panic!("expected generic error with span, got {err:?}");
        };

        assert_eq!(error, "Invalid build metadata");
        assert_eq!(
            tester.engine_state.get_span_contents(span),
            b"--build-metadata 'bad metadata!'"
        );

        Ok(())
    }

    #[test]
    fn test_invalid_level_error_points_at_level() -> nu_test_support::Result {
        let mut tester = nu_test_support::test();
        let err = tester
            .run("'1.2.3' | semver bump bogus")
            .expect_shell_error()?;

        let ShellError::Generic(GenericError {
            error,
            site: ErrorSite::Span(span),
            ..
        }) = err
        else {
            panic!("expected generic error with span, got {err:?}");
        };

        assert_eq!(error, "Invalid bump level");
        assert_eq!(tester.engine_state.get_span_contents(span), b"bogus");

        Ok(())
    }
}
