use std::{
    fs::File,
    path::{Path, PathBuf},
};

use nu_protocol::{PluginRegistryFile, PluginRegistryItem, PluginRegistryItemData, Record};
use nu_test_support::prelude::*;
use rstest::rstest;

#[derive(Debug)]
struct EmptyConfigs {
    config: PathBuf,
    env: PathBuf,
    plugin: PathBuf,
}

impl EmptyConfigs {
    #[track_caller]
    fn new(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref();
        let config = root.join("config.nu");
        let env = root.join("env.nu");
        let plugin = root.join("plugin.msgpackz");
        File::create(&config).unwrap();
        File::create(&env).unwrap();
        File::create(&plugin).unwrap();
        Self {
            config,
            env,
            plugin,
        }
    }

    fn nu(&self) -> String {
        format!(
            "
                let commands = $in
                (
                    nu --no-std-lib
                       --config {config} 
                       --env-config {env} 
                       --plugin-config {plugin} 
                       --commands $commands
                )
            ",
            config = self.config.display(),
            env = self.env.display(),
            plugin = self.plugin.display()
        )
    }
}

#[test]
#[deps(NU, NU_PLUGIN_EXAMPLE)]
fn plugin_add_then_restart_nu(playground: Playground) -> Result {
    let configs = EmptyConfigs::new(playground.path());
    let nu = configs.nu();
    let commands = format!("plugin add {}", NU_PLUGIN_EXAMPLE.path().display());
    test().run_with_data(&nu, commands).expect_value_eq("")?;
    let commands = "plugin list --engine | get name | str join ','";
    test()
        .run_with_data(&nu, commands)
        .expect_value_eq("example")
}

#[test]
#[deps(NU, NU_PLUGIN_EXAMPLE)]
fn plugin_add_in_nu_plugin_dirs_consts(playground: Playground) -> Result {
    let configs = EmptyConfigs::new(playground.path());
    let nu = configs.nu();

    let commands = format!(
        "
            $env.NU_PLUGIN_DIRS = null
            const NU_PLUGIN_DIRS = ['{}']
            plugin add {}
        ",
        NU_PLUGIN_EXAMPLE.path().parent().unwrap().display(),
        NU_PLUGIN_EXAMPLE.path().file_name().unwrap().display()
    );

    let mut tester = test();
    tester.run_with_data(&nu, commands).expect_value_eq("")?;
    tester
        .run_with_data("open $in | get plugins.name ", configs.plugin.as_path())
        .expect_value_eq(["example"])
}

#[test]
#[deps(NU, NU_PLUGIN_EXAMPLE)]
fn plugin_add_in_nu_plugin_dirs_env(playground: Playground) -> Result {
    let configs = EmptyConfigs::new(playground.path());
    let nu = configs.nu();

    let commands = format!(
        "
            $env.NU_PLUGIN_DIRS = ['{}']
            plugin add {}
        ",
        NU_PLUGIN_EXAMPLE.path().parent().unwrap().display(),
        NU_PLUGIN_EXAMPLE.path().file_name().unwrap().display()
    );

    let mut tester = test();
    tester.run_with_data(&nu, commands).expect_value_eq("")?;
    tester
        .run_with_data("open $in | get plugins.name ", configs.plugin.as_path())
        .expect_value_eq(["example"])
}

#[rstest]
#[case::unnested("test-plugin-file.msgpackz")]
#[case::nested("nested/dirs/test-plugin-file.msgpackz")]
#[nu_test_support::test]
#[deps(NU_PLUGIN_EXAMPLE)]
fn plugin_add_to_custom_path(
    #[ignore] playground: Playground,
    #[case] plugin_config_path_tail: &str,
) -> Result {
    let plugin_config = playground.path().join(plugin_config_path_tail);
    let code = format!(
        "
            plugin add --plugin-config '{plugin_config}' '{plugin}'
            open '{plugin_config}' | get plugins.name
        ",
        plugin_config = plugin_config.display(),
        plugin = NU_PLUGIN_EXAMPLE.path().display(),
    );

    test().run(code).expect_value_eq(["example"])
}

#[test]
#[deps(NU, NU_PLUGIN_EXAMPLE, NU_PLUGIN_INC)]
fn plugin_rm_then_restart_nu(playground: Playground) -> Result {
    let configs = EmptyConfigs::new(playground.path());
    let nu = configs.nu();
    let mut tester = test();

    // fill plugin config with something
    let () = tester.run(format!(
        "
            plugin add --plugin-config '{plugin_config}' '{example_plugin}'
            plugin add --plugin-config '{plugin_config}' '{inc_plugin}'
            ignore
        ",
        plugin_config = configs.plugin.display(),
        example_plugin = NU_PLUGIN_EXAMPLE.path().display(),
        inc_plugin = NU_PLUGIN_INC.path().display(),
    ))?;

    // remove the plugin
    tester
        .run_with_data(&nu, "plugin rm example")
        .expect_value_eq("")?;

    // verify plugin got removed
    tester
        .run_with_data(&nu, "plugin list | get name | to json --raw")
        .expect_value_eq(r#"["inc"]"#)
}

/// An existing but empty `--plugin-config` file should be treated as an empty registry.
#[test]
#[deps(NU)]
fn plugin_list_with_empty_custom_registry_file(playground: Playground) -> Result {
    let plugin_config = playground.path().join("empty.msgpackz");
    File::create(&plugin_config).unwrap();

    let code = format!(
        "plugin list --plugin-config '{}' | is-empty",
        plugin_config.display()
    );
    test().run(code).expect_value_eq(true)
}

#[test]
#[deps(NU)]
fn plugin_list_rejects_missing_custom_registry(playground: Playground) -> Result {
    let path = playground.path().join("custom.msgpackz");
    let code = format!("plugin list --plugin-config '{}'", path.display());
    test()
        .run::<nu_protocol::Value>(&code)
        .expect_error_code_eq("nu::shell::io::file_not_found")
}

#[test]
#[deps(NU)]
fn plugin_rm_not_found(playground: Playground) -> Result {
    let configs = EmptyConfigs::new(playground.path());
    let outcome: Record =
        test().run_with_data(format!("{} | complete", configs.nu()), "plugin rm example")?;
    assert_ne!(outcome["exit_code"], Value::test_int(0));
    assert_contains("example", outcome["stderr"].as_str().unwrap());
    Ok(())
}

#[rstest]
#[case::by_name("example".to_string())]
#[case::by_filename(NU_PLUGIN_EXAMPLE.path().display().to_string())]
#[test]
#[deps(NU, NU_PLUGIN_EXAMPLE, NU_PLUGIN_INC)]
fn plugin_rm_from_custom_path(
    #[ignore] playground: Playground,
    #[case] plugin_to_remove: String,
) -> Result {
    let configs = EmptyConfigs::new(playground.path());
    let mut tester = test();

    // fill plugin config with something
    let () = tester.run(format!(
        "
            plugin add --plugin-config '{plugin_config}' '{example_plugin}'
            plugin add --plugin-config '{plugin_config}' '{inc_plugin}'
            ignore
        ",
        plugin_config = configs.plugin.display(),
        example_plugin = NU_PLUGIN_EXAMPLE.path().display(),
        inc_plugin = NU_PLUGIN_INC.path().display(),
    ))?;

    let () = tester.run(format!(
        "plugin rm --plugin-config '{}' '{}'",
        configs.plugin.display(),
        plugin_to_remove,
    ))?;

    tester
        .run_with_data("open $in | get plugins.name", configs.plugin.as_path())
        .expect_value_eq(["inc"])
}

/// Running nu with a test plugin file that fails to parse on one plugin should just cause a warning
/// but the others should be loaded
#[test]
#[deps(NU, NU_PLUGIN_EXAMPLE)]
fn warning_on_invalid_plugin_item(playground: Playground) -> Result {
    let configs = EmptyConfigs::new(playground.path());

    let mut registry = PluginRegistryFile::new();
    registry.upsert_plugin(PluginRegistryItem {
        name: "example".into(),
        filename: NU_PLUGIN_EXAMPLE.path(),
        shell: None,
        data: PluginRegistryItemData::Valid {
            metadata: Default::default(),
            commands: Default::default(),
        },
    });
    registry.upsert_plugin(PluginRegistryItem {
        name: "badtest".into(),
        filename: playground.path().join("nu_plugin_badtest"),
        shell: None,
        data: PluginRegistryItemData::Invalid,
    });
    registry
        .write_to(File::create(configs.plugin.as_path()).unwrap(), None)
        .unwrap();

    let outcome: Record = test().run_with_data(
        format!("{} | complete", configs.nu()),
        "plugin list --engine | get name | to nuon --raw",
    )?;

    assert_eq!(outcome["exit_code"], Value::test_int(0));
    assert_eq!(outcome["stdout"], Value::test_string("[example]\n"));
    let stderr = outcome["stderr"].as_str().unwrap();
    assert_contains("registered plugin data", stderr);
    assert_contains("badtest", stderr);
    assert_contains("Failed to load 1 plugin entry", stderr);

    Ok(())
}

#[test]
#[deps(NU)]
fn plugin_use_error_not_found(playground: Playground) -> Result {
    let configs = EmptyConfigs::new(playground.path());
    PluginRegistryFile::new()
        .write_to(File::create(&configs.plugin).unwrap(), None)
        .unwrap();

    let outcome: Record = test().run_with_data(
        format!("{} | complete", configs.nu()),
        "plugin use custom_values",
    )?;
    assert_contains("Plugin not found", outcome["stderr"].as_str().unwrap());

    Ok(())
}

#[test]
#[deps(NU, NU_PLUGIN_EXAMPLE)]
fn plugin_shows_up_in_default_plugin_list_after_add(playground: Playground) -> Result {
    let configs = EmptyConfigs::new(playground.path());
    let commands = format!(
        "plugin add '{}'; plugin list | get status | to nuon --raw",
        NU_PLUGIN_EXAMPLE.path().display()
    );
    test()
        .run_with_data(configs.nu(), commands)
        .expect_value_eq("[added]")
}

#[test]
#[deps(NU, NU_PLUGIN_EXAMPLE)]
fn plugin_shows_removed_after_removing(playground: Playground) -> Result {
    let configs = EmptyConfigs::new(playground.path());
    let mut tester = test();

    let () = tester.run(format!(
        "plugin add --plugin-config '{}' '{}' | null",
        configs.plugin.display(),
        NU_PLUGIN_EXAMPLE.path().display()
    ))?;

    test()
        .run_with_data(
            configs.nu(),
            "plugin rm example; plugin list | get status | to nuon --raw",
        )
        .expect_value_eq("[removed]")
}

#[test]
#[deps(NU, NU_PLUGIN_EXAMPLE)]
fn plugin_add_and_then_use(playground: Playground) -> Result {
    let configs = EmptyConfigs::new(playground.path());
    let nu = configs.nu();
    let mut tester = test();

    let plugin_add = format!("plugin add '{}'", NU_PLUGIN_EXAMPLE.path().display());
    test()
        .run_with_data(configs.nu(), plugin_add)
        .expect_value_eq("")?;

    let plugin_use = "
        plugin use example
        plugin list --engine | get name | to nuon --raw
    ";
    tester
        .run_with_data(&nu, plugin_use)
        .expect_value_eq("[example]")
}

#[test]
#[deps(NU, NU_PLUGIN_EXAMPLE)]
fn plugin_add_and_then_use_by_filename(playground: Playground) -> Result {
    let configs = EmptyConfigs::new(playground.path());
    let nu = configs.nu();
    let mut tester = test();

    let plugin_add = format!("plugin add '{}'", NU_PLUGIN_EXAMPLE.path().display());
    test()
        .run_with_data(configs.nu(), plugin_add)
        .expect_value_eq("")?;

    let plugin_use = format!(
        "
            plugin use '{}'
            plugin list --engine | get name | to nuon --raw
        ",
        NU_PLUGIN_EXAMPLE.path().display()
    );
    tester
        .run_with_data(&nu, plugin_use)
        .expect_value_eq("[example]")
}

#[test]
#[deps(NU, NU_PLUGIN_EXAMPLE)]
fn plugin_add_then_use_with_custom_path(playground: Playground) -> Result {
    let configs = EmptyConfigs::new(playground.path());
    let nu = configs.nu();
    let mut tester = test();

    let plugin_add = format!(
        "plugin add --plugin-config '{}' '{}'",
        configs.plugin.display(),
        NU_PLUGIN_EXAMPLE.path().display()
    );
    test()
        .run_with_data(configs.nu(), plugin_add)
        .expect_value_eq("")?;

    let plugin_use = format!(
        "
            plugin use --plugin-config '{0}' example
            plugin list --engine | get name | to nuon --raw
        ",
        configs.plugin.display()
    );
    tester
        .run_with_data(&nu, plugin_use)
        .expect_value_eq("[example]")
}

#[rstest]
#[case::bare("no_such_shell", true)]
#[case::relative("./no_such_shell", false)]
#[case::parent("bin/../no_such_shell", false)]
#[nu_test_support::test]
fn plugin_add_shell_lookup(
    #[ignore] playground: Playground,
    #[case] shell: &str,
    #[case] on_path: bool,
) -> Result {
    File::create(playground.path().join("nu_plugin_x")).unwrap();
    let err = test()
        .cwd(playground.path())
        .run::<nu_protocol::Value>(format!(
            "plugin add --plugin-config x.msgpackz --shell {shell} nu_plugin_x"
        ))
        .expect_error()?;
    assert_eq!(
        err.to_string().contains("Can't find no_such_shell,"),
        on_path,
        "{err}"
    );
    Ok(())
}

#[test]
#[deps(NU)]
fn plugin_list_with_unreachable_session_registry(playground: Playground) -> Result {
    let mut configs = EmptyConfigs::new(playground.path());
    playground.file("file", b"")?;
    configs.plugin = playground.path().join("file/registry.msgpackz");
    test()
        .run_with_data(configs.nu(), "plugin list | to nuon")
        .expect_value_eq("[]")
}

#[cfg(unix)]
#[test]
#[deps(NU)]
fn plugin_list_with_custom_null_registry() -> Result {
    test()
        .run("plugin list --plugin-config /dev/null | to nuon")
        .expect_value_eq("[]")
}

#[test]
#[deps(NU)]
fn plugin_list_with_directory_as_registry(playground: Playground) -> Result {
    let mut configs = EmptyConfigs::new(playground.path());
    configs.plugin = playground.path().to_path_buf();
    test()
        .run_with_data(configs.nu(), "plugin list | to nuon")
        .expect_value_eq("[]")?;
    let code = format!(
        "plugin list --plugin-config '{}'",
        playground.path().display()
    );
    test().run::<nu_protocol::Value>(&code).expect_error()?;
    Ok(())
}
