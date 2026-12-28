use nu_protocol::ShellError;
use polars::prelude::PlRefPath;
use polars_io::cloud::{CloudOptions, CloudType};

use crate::PolarsPlugin;

mod aws;
mod azure;
mod gcp;

/// Plugins can inherit non-Unicode entries even if Nu skipped them at startup.
/// Skip those entries individually instead of letting `std::env::vars` panic.
fn unicode_env_vars() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
}

pub(crate) fn build_cloud_options(
    plugin: &PolarsPlugin,
    path: &PlRefPath,
) -> Result<Option<CloudOptions>, ShellError> {
    match path.scheme().map(CloudType::from_cloud_scheme) {
        Some(CloudType::Aws) => aws::build_cloud_options(plugin).map(Some),
        Some(CloudType::Azure) => azure::build_cloud_options().map(Some),
        Some(CloudType::Gcp) => gcp::build_cloud_options().map(Some),

        _ => Ok(None),
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::{azure, gcp};
    use polars_io::cloud::{AzureConfigKey, CloudConfig, GoogleConfigKey};
    use std::{env, ffi::OsString, process::Command};

    #[test]
    fn cloud_options_skip_non_unicode_env() {
        // Keep malformed entries out of the environment shared by other tests.
        const CHILD: &str = "NU_POLARS_TEST_NON_UNICODE";
        if env::var_os(CHILD).is_none() {
            #[cfg(unix)]
            let invalid = {
                use std::os::unix::ffi::OsStringExt;
                OsString::from_vec(vec![0xff])
            };
            #[cfg(windows)]
            let invalid = {
                use std::os::windows::ffi::OsStringExt;
                OsString::from_wide(&[0xd800])
            };

            let output = Command::new(env::current_exe().expect("test executable"))
                .args([
                    "--exact",
                    "cloud::tests::cloud_options_skip_non_unicode_env",
                ])
                .env_clear()
                .env(CHILD, &invalid)
                .env(&invalid, "ignored")
                .env("AZURE_STORAGE_ACCOUNT_NAME", "testaccount")
                .env("AZURE_STORAGE_ACCOUNT_KEY", &invalid)
                .env("SERVICE_ACCOUNT", "default.json")
                .env("GOOGLE_SERVICE_ACCOUNT", "override.json")
                .env("GOOGLE_BUCKET", &invalid)
                .output()
                .expect("run the cloud options test with a non-Unicode environment");
            // An unmatched --exact filter also exits successfully.
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        assert_eq!(
            azure::build_cloud_options().expect("Azure options").config,
            Some(CloudConfig::Azure(vec![(
                AzureConfigKey::AccountName,
                "testaccount".into(),
            )]))
        );
        assert_eq!(
            gcp::build_cloud_options().expect("GCS options").config,
            Some(CloudConfig::Gcp(vec![(
                GoogleConfigKey::ServiceAccount,
                "override.json".into(),
            )]))
        );
    }
}
